//! In-memory page map backend for format v0 engine development.

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::File,
    io::{Read, Seek, SeekFrom},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
};

use database_formats::yy::yydb::{
    header::{
        DatabaseHeader, PAGE_SIZE, SLOT_BYTES, SLOT_KIND_A, SLOT_KIND_B, encode_empty_page0, inactive_slot_offset, parse_page0_checked,
        seal_header_slot, slot_offset_for_kind,
    },
    key::TreeKey,
};
use database_types::{Error, Result};

use crate::local_io::{
    btree::RecordTree,
    pager::{DecodedPage, PageStore},
    view::{LiveViews, PageView},
};

/// Lazy reader for a `YDPG` main file.
///
/// Opening a database attaches this source instead of copying every page image
/// into the resident map. A page read on demand stays resident for later
/// lookups, so a reopen pays for the pages the workload actually visits.
#[derive(Debug)]
pub struct MainFileSource {
    page_count: AtomicU32,
    /// Shared seek handle so a read does not reopen the file per page.
    file: Mutex<File>,
}

impl MainFileSource {
    /// Bind a source to an already opened main file and its page bound.
    pub fn new(file: File, page_count: u32) -> Self {
        Self { page_count: AtomicU32::new(page_count), file: Mutex::new(file) }
    }

    /// Number of pages the main file holds.
    pub fn page_count(&self) -> u32 {
        self.page_count.load(Ordering::Acquire)
    }

    /// Record that a checkpoint extended the main file to `page_count` pages.
    pub fn grow_to(&self, page_count: u32) {
        self.page_count.fetch_max(page_count, Ordering::AcqRel);
    }

    fn read_page(&self, page_id: u32) -> Result<Option<Vec<u8>>> {
        if page_id >= self.page_count() {
            return Ok(None);
        }
        let mut file = self.file.lock().map_err(|_| Error::Corrupt("main file handle poisoned"))?;
        file.seek(SeekFrom::Start(u64::from(page_id) * PAGE_SIZE as u64))?;
        let mut image = vec![0_u8; PAGE_SIZE];
        file.read_exact(&mut image)?;
        Ok(Some(image))
    }
}

/// Bound on lazily read page images kept in memory (4 KiB each).
const LAZY_PAGE_CACHE: usize = 1024;

/// Estimated resident cost of one decoded page: the 4 KiB image plus its
/// decoded cells/separators, which approximately duplicate the image payload.
pub(crate) const DECODED_PAGE_ESTIMATE_BYTES: usize = PAGE_SIZE * 2;

/// Keep only the images live views actually read: for each pinned generation,
/// the newest recorded entry at or below it. Entries are ascending by the
/// generation their image became current in, so one pass per view marks the
/// survivors and everything else is dropped.
fn retain_view_predecessors(entries: &mut Vec<(u64, Vec<u8>)>, live: &[u64]) {
    let mut keep = vec![false; entries.len()];
    for &generation in live {
        if let Some(position) = entries.iter().rposition(|(recorded, _)| *recorded <= generation) {
            keep[position] = true;
        }
    }
    let mut index = 0;
    entries.retain(|_| {
        let kept = keep[index];
        index += 1;
        kept
    });
}

/// Process-local page store used by tests and the memory storage profile.
#[derive(Debug, Default)]
pub struct MemoryPager {
    pages: BTreeMap<u32, Vec<u8>>,
    /// Main file that backs pages which are not resident yet.
    source: Option<Arc<MainFileSource>>,
    /// Bounded read cache for pages pulled from the main file.
    lazy_pages: RefCell<HashMap<u32, Vec<u8>>>,
    /// Pages written since the last [`Self::clear_dirty`]. A publish transaction
    /// brackets its mutation with `clear_dirty` / `take_dirty_pages` so the
    /// changed-page set comes from the writes themselves instead of a full
    /// before/after page-map comparison.
    dirty: BTreeSet<u32>,
    /// Active header parsed from page 0, refreshed whenever page 0 is written.
    header_cache: RefCell<Option<DatabaseHeader>>,
    /// Pages decoded by read paths, dropped when the same page id is rewritten.
    decoded: RefCell<HashMap<u32, Arc<DecodedPage>>>,
    /// Committed publication generation: the number of durability barriers this
    /// pager's image has passed. A `PageView` pins this value; pages written by
    /// the publication currently in flight carry `committed_gen + 1` and stay
    /// invisible to every pinned view until the barrier succeeds .
    committed_gen: u64,
    /// Page id → generation the resident image belongs to. An id absent from
    /// this map was never written since the pager loaded its image, so the
    /// resident (or main-file) content is the content of generation 0.
    page_gen: BTreeMap<u32, u64>,
    /// Page id → `(generation the image belonged to, image)` for every pre-image
    /// a pinned view may still name. Recorded only while a view is live and
    /// pruned on every successful publication, so retention is bounded by the
    /// live views' reach .
    versions: BTreeMap<u32, Vec<(u64, Vec<u8>)>>,
    /// Live view registry shared with every handle this pager hands out.
    live: Arc<LiveViews>,
    /// Main-file page reads performed by [`Self::get_page`], for the read-view
    /// amplification contract: a cold point read must cost a root-to-leaf path,
    /// not the page count.
    source_reads: std::cell::Cell<u64>,
    /// Maximum bytes this pager may retain across resident pages, the lazy
    /// read cache, decoded-page cache and live-view versions. Zero disables the
    /// limit (the default for standalone pagers).
    memory_limit: u64,
    /// Cached sum of `versions` image bytes, updated whenever the version index
    /// is rewritten or pruned.
    versions_bytes: usize,
}

impl MemoryPager {
    /// Create an empty pager with only page 0 header installed.
    pub fn new_empty(database_id: [u8; 16], storage_layout: u8) -> Self {
        let page0 = encode_empty_page0(database_id, storage_layout);
        let mut pager = Self::default();
        pager.pages.insert(0, page0);
        pager
    }

    /// Configured memory budget in bytes; zero means unlimited.
    pub fn memory_limit(&self) -> u64 {
        self.memory_limit
    }

    /// Set the memory budget in bytes; zero disables it. The caller is
    /// responsible for reclaiming or rejecting an over-budget current image.
    pub fn set_memory_limit(&mut self, bytes: u64) {
        self.memory_limit = bytes;
    }

    /// Bytes retained by this pager's resident page map, lazy cache, decoded
    /// page cache and live-view version index.
    pub fn memory_usage(&self) -> usize {
        let pages = self.pages.len().saturating_mul(PAGE_SIZE);
        let lazy = self.lazy_pages.borrow().len().saturating_mul(PAGE_SIZE);
        let decoded = self.decoded.borrow().len().saturating_mul(DECODED_PAGE_ESTIMATE_BYTES);
        pages.saturating_add(lazy).saturating_add(decoded).saturating_add(self.versions_bytes)
    }

    /// Whether another `extra` resident bytes fit in the configured budget.
    fn memory_fits(&self, extra: usize) -> bool {
        self.memory_limit == 0 || (self.memory_usage() as u64).saturating_add(extra as u64) <= self.memory_limit
    }

    fn memory_budget_error(&self, requested: usize) -> Error {
        Error::MemoryBudgetExceeded {
            limit_bytes: self.memory_limit,
            used_bytes: self.memory_usage() as u64,
            requested_bytes: requested as u64,
        }
    }

    /// Drop both read caches, returning their bytes to the budget. Resident
    /// and version pages are untouched.
    pub fn drop_read_caches(&self) {
        self.lazy_pages.borrow_mut().clear();
        self.decoded.borrow_mut().clear();
    }

    /// Drop every clean, already-durable resident page except page 0 and clear
    /// both read caches. Only call this after a successful checkpoint, when the
    /// main file contains every committed page.
    pub fn evict_clean_pages(&mut self) {
        self.lazy_pages.borrow_mut().clear();
        self.decoded.borrow_mut().clear();
        let evictable: Vec<u32> = self.pages.keys().copied().filter(|page_id| *page_id != 0 && !self.dirty.contains(page_id)).collect();
        for page_id in evictable {
            self.pages.remove(&page_id);
        }
    }

    /// Refuse a query working set larger than the configured budget before the
    /// caller retains another decoded page.
    pub fn ensure_working_pages(&self, pages: usize) -> Result<()> {
        if self.memory_limit == 0 {
            return Ok(());
        }
        let decoded = self.decoded.borrow().len().saturating_mul(DECODED_PAGE_ESTIMATE_BYTES);
        let other = self.memory_usage().saturating_sub(decoded);
        let needed = pages.saturating_mul(DECODED_PAGE_ESTIMATE_BYTES);
        if (other as u64).saturating_add(needed as u64) > self.memory_limit {
            return Err(Error::MemoryBudgetExceeded {
                limit_bytes: self.memory_limit,
                used_bytes: other as u64,
                requested_bytes: needed as u64,
            });
        }
        Ok(())
    }

    /// Refuse an owned scan result larger than the configured budget.
    pub fn ensure_working_bytes(&self, bytes: usize) -> Result<()> {
        if self.memory_limit == 0 {
            return Ok(());
        }
        let used = self.memory_usage();
        if (used as u64).saturating_add(bytes as u64) > self.memory_limit {
            return Err(self.memory_budget_error(bytes));
        }
        Ok(())
    }

    /// Load page 0 and return the active database header.
    pub fn header(&self) -> Result<DatabaseHeader> {
        if let Some(header) = self.header_cache.borrow().as_ref() {
            return Ok(header.clone());
        }
        let page0 = self.get_page(0)?.ok_or(Error::Corrupt("missing page0"))?;
        let header = parse_page0_checked(&page0)?;
        *self.header_cache.borrow_mut() = Some(header.clone());
        Ok(header)
    }

    /// Back pages that are not resident with a lazily read main file.
    pub fn attach_source(&mut self, source: Arc<MainFileSource>) {
        self.source = Some(source);
    }

    /// Read a page by id, pulling it from the main file when it is not resident.
    ///
    /// Pages read from the main file land in a bounded cache so a scan or a
    /// burst of point gets does not re-read the same image from disk.
    pub fn get_page(&self, page_id: u32) -> Result<Option<Vec<u8>>> {
        if let Some(image) = self.pages.get(&page_id) {
            return Ok(Some(image.clone()));
        }
        if let Some(image) = self.lazy_pages.borrow().get(&page_id) {
            return Ok(Some(image.clone()));
        }
        let Some(source) = &self.source
        else {
            return Ok(None);
        };
        self.source_reads.set(self.source_reads.get() + 1);
        let Some(image) = source.read_page(page_id)?
        else {
            return Ok(None);
        };
        let cache_len = self.lazy_pages.borrow().len();
        if cache_len < LAZY_PAGE_CACHE {
            if self.memory_limit > 0 && !self.memory_fits(PAGE_SIZE) {
                self.lazy_pages.borrow_mut().clear();
            }
            if self.memory_limit == 0 || self.memory_fits(PAGE_SIZE) {
                self.lazy_pages.borrow_mut().insert(page_id, image.clone());
            }
        }
        Ok(Some(image))
    }

    /// Write or replace a full page image.
    ///
    /// While a page view is live, the pre-image is recorded in the version index
    /// under the generation it belonged to, so every pinned reader keeps seeing
    /// the page it pinned even after this write lands . The new image is
    /// stamped with the in-flight generation `committed_gen + 1`, invisible to
    /// every pinned view until [`Self::commit_round`] confirms the barrier.
    pub fn put_page(&mut self, page_id: u32, image: Vec<u8>) -> Result<()> {
        let round = self.committed_gen + 1;
        self.put_page_at(page_id, image, round)
    }

    /// Write a page that belongs to the committed generation itself, not to an
    /// in-flight publication: maintenance rewrites of the durable image (the
    /// checkpoint header slot) must not look like a newer generation to pinned
    /// views. The replaced image is still captured when it belonged to an
    /// older generation, so views keep reading what they pinned.
    pub(crate) fn put_page_durable(&mut self, page_id: u32, image: Vec<u8>) -> Result<()> {
        let durable = self.committed_gen;
        self.put_page_at(page_id, image, durable)
    }

    fn put_page_at(&mut self, page_id: u32, image: Vec<u8>, write_gen: u64) -> Result<()> {
        if image.len() != PAGE_SIZE {
            return Err(Error::Corrupt("page image wrong size"));
        }
        let page_add = if self.pages.contains_key(&page_id) { 0 } else { PAGE_SIZE };
        // Capture the pre-image whenever a live view could still name the
        // generation it belongs to and the new image belongs to a different
        // one. An in-flight round (`committed_gen + 1`) always differs from any
        // pinned generation; a durable rewrite differs only when the page was
        // stamped by an earlier generation.
        let mut version_add = 0usize;
        let mut version: Option<(u64, Vec<u8>)> = None;
        if self.live.oldest().is_some() {
            let previous_gen = self.page_gen.get(&page_id).copied();
            let old_gen = previous_gen.unwrap_or(0);
            if old_gen != write_gen {
                let previous = match self.pages.get(&page_id).cloned() {
                    Some(previous) => Some(previous),
                    None => self.get_page(page_id)?,
                };
                if let Some(previous) = previous {
                    version_add = previous.len();
                    version = Some((old_gen, previous));
                }
            }
        }
        let extra = page_add.saturating_add(version_add);
        if self.memory_limit > 0 && !self.memory_fits(extra) {
            self.drop_read_caches();
            // Rewriting a resident page allocates nothing: when the footprint is
            // already over budget (for example while a checkpoint folds pages
            // before eviction), still let the write through. Only growth is refused.
            if extra > 0 && !self.memory_fits(extra) {
                return Err(self.memory_budget_error(extra));
            }
        }
        if let Some(entry) = version {
            self.versions.entry(page_id).or_default().push(entry);
            self.versions_bytes = self.versions_bytes.saturating_add(version_add);
        }
        self.pages.insert(page_id, image);
        self.page_gen.insert(page_id, write_gen);
        self.dirty.insert(page_id);
        self.lazy_pages.borrow_mut().remove(&page_id);
        self.decoded.borrow_mut().remove(&page_id);
        if page_id == 0 {
            *self.header_cache.borrow_mut() = None;
        }
        Ok(())
    }

    /// Committed publication generation.
    pub(crate) fn committed_gen(&self) -> u64 {
        self.committed_gen
    }

    /// The live-view registry this pager prunes versions against.
    pub(crate) fn live_views(&self) -> Arc<LiveViews> {
        Arc::clone(&self.live)
    }

    /// Share one live-view registry across a rebuilt resident image.
    pub(crate) fn attach_live_views(&mut self, live: Arc<LiveViews>) {
        self.live = live;
    }

    /// Pin a read-only page view of the current committed generation .
    pub fn page_view(&self) -> PageView {
        PageView::new(self.committed_gen, Arc::clone(&self.live))
    }

    /// Confirm the in-flight publication: the pages written since the last
    /// barrier become the committed generation, and versions no live view can
    /// reach are dropped.
    pub fn commit_round(&mut self) {
        self.committed_gen += 1;
        self.prune_versions();
    }

    /// Resolve one page as of a pinned generation: the resident image when no
    /// later publication touched it, the newest recorded pre-image otherwise.
    pub(crate) fn page_at(&self, page_id: u32, generation: u64) -> Result<Option<Vec<u8>>> {
        if self.page_gen.get(&page_id).is_none_or(|written| *written <= generation) {
            return self.get_page(page_id);
        }
        if let Some(entries) = self.versions.get(&page_id) {
            if let Some((_, image)) = entries.iter().rev().find(|(recorded, _)| *recorded <= generation) {
                return Ok(Some(image.clone()));
            }
        }
        // The page id was allocated by a publication after the pinned
        // generation: it did not exist in the view's image.
        Ok(None)
    }

    /// Bytes retained by the version index. Observation surface for the
    /// long-read budget: growth is bounded by live views times the pages the
    /// publications between them touch.
    pub fn version_bytes(&self) -> usize {
        self.versions.values().map(|entries| entries.iter().map(|(_, image)| image.len()).sum::<usize>()).sum()
    }

    /// Main-file page reads performed through [`Self::get_page`] so far.
    pub fn source_reads(&self) -> u64 {
        self.source_reads.get()
    }

    /// Drop every version no live view reads. A view at generation `V` reads
    /// exactly one image per page — the newest recorded image at or below `V` —
    /// so retention per page is bounded by the number of live views, not by
    /// how many publications happened since they pinned . With no live
    /// views, the whole index goes.
    fn prune_versions(&mut self) {
        let live = self.live.generations();
        if live.is_empty() {
            self.versions.clear();
            self.versions_bytes = 0;
            return;
        }
        for entries in self.versions.values_mut() {
            retain_view_predecessors(entries, &live);
        }
        self.versions.retain(|_, entries| !entries.is_empty());
        self.versions_bytes = self.versions.values().map(|entries| entries.iter().map(|(_, image)| image.len()).sum::<usize>()).sum();
    }

    /// Versions carried across a durable-prefix realignment: keep exactly the
    /// images live views read, so a failed publication that forces the reload
    /// does not corrupt older pinned readers.
    pub(crate) fn take_versions_for_live(&mut self) -> BTreeMap<u32, Vec<(u64, Vec<u8>)>> {
        let live = self.live.generations();
        let mut carried = std::mem::take(&mut self.versions);
        self.versions_bytes = 0;
        if live.is_empty() {
            carried.clear();
            return carried;
        }
        for entries in carried.values_mut() {
            retain_view_predecessors(entries, &live);
        }
        carried.retain(|_, entries| !entries.is_empty());
        carried
    }

    /// Re-establish the generation state on a pager rebuilt by a realignment:
    /// the durable prefix is generation `committed_gen`, every replayed page
    /// belongs to it, and the carried versions restore the pinned readers.
    pub(crate) fn restore_after_realign(&mut self, committed_gen: u64, versions: BTreeMap<u32, Vec<(u64, Vec<u8>)>>) {
        self.committed_gen = committed_gen;
        for generation in self.page_gen.values_mut() {
            *generation = committed_gen;
        }
        self.versions_bytes = versions.values().map(|entries| entries.iter().map(|(_, image)| image.len()).sum::<usize>()).sum();
        self.versions = versions;
    }

    /// Decoded page cached by the read paths, if present.
    pub fn decoded_page(&self, page_id: u32) -> Option<Arc<DecodedPage>> {
        self.decoded.borrow().get(&page_id).cloned()
    }

    /// Remember a decoded page. The cache is reset wholesale at a fixed bound
    /// rather than maintained as an LRU; decoded pages are small relative to
    /// the page map they shadow.
    pub fn store_decoded_page(&mut self, page_id: u32, page: Arc<DecodedPage>) {
        {
            let mut decoded = self.decoded.borrow_mut();
            if decoded.len() >= 8_192 {
                decoded.clear();
            }
        }
        if self.memory_limit > 0 && !self.memory_fits(DECODED_PAGE_ESTIMATE_BYTES) {
            self.decoded.borrow_mut().clear();
        }
        if self.memory_limit == 0 || self.memory_fits(DECODED_PAGE_ESTIMATE_BYTES) {
            self.decoded.borrow_mut().insert(page_id, page);
        }
    }

    /// Forget the dirty set without consuming it, used when a transaction is
    /// abandoned before publishing.
    pub fn clear_dirty(&mut self) {
        self.dirty.clear();
    }

    /// Drain the pages written since the last `clear_dirty` in ascending id
    /// order. Pages removed from the map while dirty are skipped, which matches
    /// the old full-diff behaviour where a vanished page was never published.
    pub fn take_dirty_pages(&mut self) -> Vec<(u32, Vec<u8>)> {
        let dirty = std::mem::take(&mut self.dirty);
        dirty.into_iter().filter_map(|page_id| self.pages.get(&page_id).map(|image| (page_id, image.clone()))).collect()
    }

    /// Page bound including page 0, covering both resident and main-file pages.
    pub fn page_count(&self) -> usize {
        let resident = self.pages.keys().next_back().map(|id| *id as usize + 1).unwrap_or(0);
        resident.max(self.source.as_ref().map(|source| source.page_count() as usize).unwrap_or(0))
    }

    /// Record that a checkpoint extended the attached main file.
    pub fn grow_source_pages(&self, page_count: u32) {
        if let Some(source) = &self.source {
            source.grow_to(page_count);
        }
    }

    /// Allocate the next unused page id above the current max.
    pub fn alloc_page_id(&mut self) -> Result<u32> {
        let max_resident = self.pages.keys().next_back().copied().unwrap_or(0);
        let max_source = self.source.as_ref().map(|source| source.page_count().saturating_sub(1)).unwrap_or(0);
        Ok(max_resident.max(max_source) + 1)
    }

    /// Snapshot of resident pages only; never materializes the main file.
    /// Checkpoint uses this so a large database does not load every page at
    /// once just to rewrite the pages already in memory.
    pub fn resident_pages_snapshot(&self) -> BTreeMap<u32, Vec<u8>> {
        self.pages.clone()
    }

    /// Snapshot of every page, materialising lazily read main-file pages.
    pub fn pages_snapshot(&self) -> Result<BTreeMap<u32, Vec<u8>>> {
        let mut pages = self.pages.clone();
        for (page_id, image) in self.lazy_pages.borrow().iter() {
            pages.entry(*page_id).or_insert_with(|| image.clone());
        }
        if let Some(source) = &self.source {
            for page_id in 0..source.page_count() {
                if !pages.contains_key(&page_id) {
                    if let Some(image) = source.read_page(page_id)? {
                        pages.insert(page_id, image);
                    }
                }
            }
        }
        Ok(pages)
    }

    /// Bump `generation` and `checkpoint_lsn` by writing the inactive header slot only.
    pub fn bump_checkpoint_slot(&mut self, checkpoint_lsn: u64) -> Result<()> {
        let header = self.header()?;
        let active_offset = slot_offset_for_kind(header.slot.slot_kind);
        let inactive_offset = inactive_slot_offset(active_offset);
        let inactive_kind = if inactive_offset == 0 { SLOT_KIND_A } else { SLOT_KIND_B };
        let next_generation = header.slot.generation.saturating_add(1);
        let page0 = self.get_page(0)?.ok_or(Error::Corrupt("missing page0"))?.clone();
        let mut updated = page0;
        let active_slot = updated[active_offset..active_offset + SLOT_BYTES].to_vec();
        updated[inactive_offset..inactive_offset + SLOT_BYTES].copy_from_slice(&active_slot);
        updated[inactive_offset + 5] = inactive_kind;
        updated[inactive_offset + 6..inactive_offset + 14].copy_from_slice(&next_generation.to_le_bytes());
        updated[inactive_offset + 14..inactive_offset + 22].copy_from_slice(&checkpoint_lsn.to_le_bytes());
        seal_header_slot(&mut updated, inactive_offset)?;
        self.put_page_durable(0, updated)?;
        Ok(())
    }

    /// Update `record_root` in the active header slot on page 0.
    pub fn set_record_root(&mut self, page_id: u32) -> Result<()> {
        let header = self.header()?;
        let active_offset = slot_offset_for_kind(header.slot.slot_kind);
        let page0 = self.get_page(0)?.ok_or(Error::Corrupt("missing page0"))?.clone();
        let mut updated = page0;
        updated[active_offset + 48..active_offset + 52].copy_from_slice(&page_id.to_le_bytes());
        seal_header_slot(&mut updated, active_offset)?;
        self.put_page(0, updated)?;
        Ok(())
    }

    /// User KV put on the record tree.
    pub fn put_kv(&mut self, key: impl AsRef<[u8]>, value: &[u8]) -> Result<()> {
        RecordTree::open(self).put(TreeKey::user_record(key), value.to_vec())
    }

    /// Insert or replace several user KV rows in one record-tree traversal.
    pub fn put_kv_batch(&mut self, rows: Vec<(Vec<u8>, Vec<u8>)>) -> Result<()> {
        let rows = rows.into_iter().map(|(key, value)| (TreeKey::user_record(key), value)).collect();
        RecordTree::open(self).put_batch(rows)
    }

    /// User KV get from the record tree.
    pub fn get_kv(&mut self, key: impl AsRef<[u8]>) -> Result<Option<Vec<u8>>> {
        RecordTree::open(self).get(&TreeKey::user_record(key))
    }

    /// User KV delete from the record tree.
    pub fn delete_kv(&mut self, key: impl AsRef<[u8]>) -> Result<bool> {
        RecordTree::open(self).delete(&TreeKey::user_record(key))
    }

    /// Enumerate every record-tree cell.
    pub fn scan_kv(&mut self) -> Result<Vec<(TreeKey, Vec<u8>)>> {
        RecordTree::open(self).scan_all()
    }

    /// Enumerate record-tree cells whose user key lies in `[start, end)`.
    pub fn scan_kv_range(&mut self, start: impl AsRef<[u8]>, end: Option<&[u8]>) -> Result<Vec<(TreeKey, Vec<u8>)>> {
        let end = end.map(TreeKey::user_record);
        RecordTree::open(self).scan_range(&TreeKey::user_record(start), end.as_ref())
    }

    /// Enumerate at most `limit` record-tree cells whose user key lies in `[start, end)`.
    pub fn scan_kv_range_limited(&mut self, start: impl AsRef<[u8]>, end: Option<&[u8]>, limit: usize) -> Result<Vec<(TreeKey, Vec<u8>)>> {
        let end = end.map(TreeKey::user_record);
        RecordTree::open(self).scan_range_limited(&TreeKey::user_record(start), end.as_ref(), limit)
    }

    /// Collect the decoded leaf pages holding user keys in `[start, end)`.
    ///
    /// Returns reference-counted handles to the pages already decoded for this
    /// pager, so a read-only caller decodes rows out of those images instead of
    /// copying every stored cell into a fresh map.
    pub fn leaf_pages_range(&mut self, start: impl AsRef<[u8]>, end: Option<&[u8]>) -> Result<Vec<Arc<DecodedPage>>> {
        let end = end.map(TreeKey::user_record);
        let mut pages = Vec::new();
        RecordTree::open(self).collect_leaf_pages(&TreeKey::user_record(start), end.as_ref(), &mut pages)?;
        Ok(pages)
    }
}

impl PageStore for MemoryPager {
    fn header(&self) -> Result<DatabaseHeader> {
        MemoryPager::header(self)
    }

    fn get_page(&self, page_id: u32) -> Result<Option<Vec<u8>>> {
        MemoryPager::get_page(self, page_id)
    }

    fn put_page(&mut self, page_id: u32, image: Vec<u8>) -> Result<()> {
        MemoryPager::put_page(self, page_id, image)
    }

    fn alloc_page_id(&mut self) -> Result<u32> {
        MemoryPager::alloc_page_id(self)
    }

    fn set_record_root(&mut self, page_id: u32) -> Result<()> {
        MemoryPager::set_record_root(self, page_id)
    }

    fn decoded_page(&self, page_id: u32) -> Option<Arc<DecodedPage>> {
        MemoryPager::decoded_page(self, page_id)
    }

    fn store_decoded_page(&mut self, page_id: u32, page: Arc<DecodedPage>) {
        MemoryPager::store_decoded_page(self, page_id, page);
    }

    fn ensure_working_pages(&self, pages: usize) -> Result<()> {
        MemoryPager::ensure_working_pages(self, pages)
    }

    fn ensure_working_bytes(&self, bytes: usize) -> Result<()> {
        MemoryPager::ensure_working_bytes(self, bytes)
    }
}
