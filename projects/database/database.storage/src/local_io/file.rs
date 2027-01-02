//! `YDPG` file-backed pager with optional `YYWL` v0 sidecar.

use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use database_formats::yy::{
    yydb::{
        crc32c::crc32c,
        header::{
            DatabaseHeader, PAGE_MAGIC, PAGE_SIZE, corrupt_header_slot_checksum, inactive_slot_offset, parse_page0_checked,
            slot_offset_for_kind,
        },
        key::TreeKey,
    },
    yywl::{
        blob_refs::BlobManifestDelta,
        wal::{committed_tail_lsn, committed_transactions},
    },
};
use database_types::{Error, Result};

use crate::local_io::{
    btree::RecordTree,
    memory::{MainFileSource, MemoryPager},
    pager::PageStore,
    shm::{shm_sidecar_path, sync_shm_from_commit, sync_shm_from_wal},
    view::{PageView, ViewStore},
    wal_append::{
        FRAME_TXN_BEGIN, RecoveryReport, WalWriteStats, WalWriter, read_wal_file, replay_wal_pages_after, truncate_wal_records,
        truncate_wal_torn_tail, wal_sidecar_path,
    },
};

/// Cumulative publication counters for [`FilePager`].
///
/// Measurement surface only. Counters describe the work a publication already
/// performed, so reading them never changes frames, ordering or durability.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PublishStats {
    /// WAL append counters, including one durability barrier per group.
    pub wal: WalWriteStats,
    /// `-shm` mirror writes performed after commits.
    pub shm_writes: u64,
    /// Time spent writing the `-shm` mirror.
    pub shm_ns: u128,
    /// Batched delta publications (group-commit barriers) run by this pager.
    /// One entry per [`FilePager::try_publish_delta_batch`] call that reached
    /// the journal, so `wal.fsyncs == delta_batches + single_publishes` is the
    /// group-commit contract made countable.
    pub delta_batches: u64,
}

/// A publication that failed, carrying the verdict the durability contract needs.
///
/// The storage layer separates a commit that provably landed nothing (the same
/// commit may be retried immediately) from one whose result is unknown (the
/// writer must stop until recovery re-establishes the durable prefix). One rule
/// decides it, never an error-code table: the attempt may be durable as soon as
/// its bytes can no longer be proven absent from the durable target.
#[derive(Debug)]
pub struct PublicationFailure {
    /// Failure the publication itself reported.
    pub error: Error,
    /// Whether the failed attempt may have left its bytes on disk.
    pub may_be_durable: bool,
}

impl From<PublicationFailure> for Error {
    fn from(failure: PublicationFailure) -> Self {
        failure.error
    }
}

/// Durable state a recovery pass re-established, kept apart from the report so
/// the `-shm` mirror can be refreshed only by callers that ask for it.
struct DurablePrefix {
    /// Recovery report describing the confirmed prefix.
    report: RecoveryReport,
    /// Highest commit LSN the journal published, before the checkpoint floor.
    committed_tail_lsn: u64,
    /// Journal length after the torn tail was dropped.
    file_bytes: u64,
    /// Whether a `-wal` sidecar was present for this scan.
    sidecar_present: bool,
}

/// Persistent page store backed by a single `YDPG` main file.
pub struct FilePager {
    path: PathBuf,
    /// Identity read from the durable page 0 header, refreshed whenever that
    /// image is (re)loaded. It never changes for one database file.
    database_id: [u8; 16],
    inner: MemoryPager,
    wal_enabled: bool,
    wal: Option<WalWriter>,
    last_recovery: RecoveryReport,
    /// WAL scan results the last recovery pass produced, consumed by
    /// [`FilePager::ensure_wal`] so opening scans the sidecar exactly once.
    recovered_wal: Option<RecoveredWal>,
    /// Whether the sidecar holds frames the main file does not yet contain.
    pending_wal: bool,
    shm_writes: u64,
    shm_ns: u128,
    delta_batches: u64,
    /// WAL writer counters retired by a checkpoint, recovery or mode switch,
    /// kept so `publish_stats` describes the handle's whole lifetime instead of
    /// resetting whenever the append writer is reopened.
    wal_total: WalWriteStats,
    /// Test-only barrier injection carried onto each freshly opened writer.
    fail_syncs: usize,
    sync_delay_ms: u64,
}

/// Tail state a recovery pass already derived from the WAL sidecar.
#[derive(Debug, Clone, Copy)]
struct RecoveredWal {
    /// Highest frame LSN in the sidecar.
    tail_lsn: u64,
    /// Transaction id the next append continues from.
    next_txid: u64,
    /// Sidecar length after the torn tail was truncated.
    file_bytes: u64,
}

impl FilePager {
    /// Create a new database file or open an existing `YDPG` main file.
    pub fn open(path: impl AsRef<Path>, enable_wal: bool) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let existed = path.exists();
        let inner = if existed { open_main_file(&path)? } else { MemoryPager::new_empty(fresh_database_id(&path), 0x01) };
        let database_id = inner.header()?.slot.database_id;
        let mut file_pager = Self {
            path: path.clone(),
            database_id,
            inner,
            wal_enabled: enable_wal,
            wal: None,
            last_recovery: RecoveryReport::default(),
            recovered_wal: None,
            pending_wal: false,
            shm_writes: 0,
            shm_ns: 0,
            delta_batches: 0,
            wal_total: WalWriteStats::default(),
            fail_syncs: 0,
            sync_delay_ms: 0,
        };
        if !existed {
            file_pager.persist_all()?;
        }
        if enable_wal {
            // Recovery reads the sidecar once. The append writer opens on the
            // first publication instead, so an open that never writes pays
            // neither the sidecar creation nor the `-shm` mirror.
            file_pager.recover()?;
        }
        Ok(file_pager)
    }

    /// Main file path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Identity persisted in the durable page 0 header.
    pub fn database_id(&self) -> [u8; 16] {
        self.database_id
    }

    /// WAL sidecar path when enabled.
    ///
    /// The path is reported for every WAL-enabled handle. The file itself only
    /// exists once a publication created it, so callers must not infer its
    /// presence from this value.
    pub fn wal_path(&self) -> Option<PathBuf> {
        (self.wal_enabled || self.wal.is_some()).then(|| wal_sidecar_path(&self.path))
    }

    /// Apply record-tree mutations and publish them as one WAL transaction or write batch.
    pub fn mutate_with_publish<F>(&mut self, mutate: F) -> Result<()>
    where
        F: FnOnce(&mut MemoryPager) -> Result<()>,
    {
        self.mutate_with_publish_blob_refs(mutate, &[])
    }

    /// Like [`mutate_with_publish`] but also records `.yydx` blob manifest deltas in WAL.
    pub fn mutate_with_publish_blob_refs<F>(&mut self, mutate: F, blob_refs: &[BlobManifestDelta]) -> Result<()>
    where
        F: FnOnce(&mut MemoryPager) -> Result<()>,
    {
        self.try_mutate_with_publish_blob_refs(mutate, blob_refs).map_err(|failure| failure.error)
    }

    /// Apply a mutation, publish it, and classify a failed publication.
    ///
    /// A publication that failed before handing any byte to the journal reports
    /// `may_be_durable: false`, so the caller may retry the same commit. A
    /// publication whose frames may have reached the journal (or whose later
    /// publication step failed after the barrier) reports `true`: the caller
    /// must stop writing until [`Self::recover`] confirms the prefix.
    ///
    /// Either way the pager first realigns its resident pages to the durable
    /// committed prefix. A failed publication leaves its page images in memory
    /// and a checkpoint writes every resident page, so without the realignment
    /// an uncommitted candidate would become durable without a commit frame.
    pub fn try_mutate_with_publish_blob_refs<F>(
        &mut self,
        mutate: F,
        blob_refs: &[BlobManifestDelta],
    ) -> std::result::Result<(), PublicationFailure>
    where
        F: FnOnce(&mut MemoryPager) -> Result<()>,
    {
        self.inner.clear_dirty();
        if let Err(error) = mutate(&mut self.inner) {
            let mut failure = PublicationFailure { error, may_be_durable: false };
            if self.rescan_durable_prefix().is_err() {
                failure.may_be_durable = true;
            }
            return Err(failure);
        }
        let changed = self.inner.take_dirty_pages();
        self.try_publish(changed, blob_refs)
    }

    /// Publish a prepared page set, realigning to the durable prefix on failure.
    fn try_publish(&mut self, changed: Vec<(u32, Vec<u8>)>, blob_refs: &[BlobManifestDelta]) -> std::result::Result<(), PublicationFailure> {
        self.try_publish_txns(vec![(changed, blob_refs.to_vec())])
    }

    /// Publish several prepared transactions under one durability barrier.
    ///
    /// This is the single publication pipeline: a lone transaction is a group
    /// of one and takes the exact same path as a batched group commit. Every
    /// transaction keeps its own commit frames; the barrier and the `-shm`
    /// mirror run once for the group. A failure realigns the resident image to
    /// the durable committed prefix before it is reported, because the failed
    /// candidates are still in memory and a checkpoint publishes every
    /// resident page.
    fn try_publish_txns(&mut self, txns: Vec<(Vec<(u32, Vec<u8>)>, Vec<BlobManifestDelta>)>) -> std::result::Result<(), PublicationFailure> {
        let txns: Vec<_> = txns.into_iter().filter(|(pages, blob_refs)| !pages.is_empty() || !blob_refs.is_empty()).collect();
        if txns.is_empty() {
            return Ok(());
        }
        let refs: Vec<(&[(u32, Vec<u8>)], &[BlobManifestDelta])> =
            txns.iter().map(|(pages, blob_refs)| (pages.as_slice(), blob_refs.as_slice())).collect();
        let mut failure = match self.publish_txns(&refs) {
            // The barrier passed: the in-flight pages become the committed
            // generation and versions no live view can reach are dropped.
            Ok(()) => {
                self.inner.commit_round();
                return Ok(());
            }
            Err(failure) => failure,
        };
        // A prefix that cannot be re-established is a prefix whose contents are
        // not known, which is the same verdict as bytes that cannot be proven
        // absent: the writer stops and the caller runs recovery.
        if self.rescan_durable_prefix().is_err() {
            failure.may_be_durable = true;
        }
        Err(failure)
    }

    /// Apply each item's mutation to the resident image in order, collect its
    /// dirty pages as its own transaction, and publish the whole group under a
    /// single durability barrier.
    ///
    /// Later items see earlier items' pages in the same pager, which is the
    /// storage-side counterpart of the group-commit contract: a candidate
    /// inside the group is visible to the candidates behind it. A mutation that
    /// fails mid-group lands no byte in the journal, but the earlier items'
    /// pages are already resident, so the pager realigns to the durable prefix
    /// before reporting the failure.
    pub fn try_publish_delta_batch<F>(
        &mut self,
        count: usize,
        blob_refs: &[Vec<BlobManifestDelta>],
        mut mutate: F,
    ) -> std::result::Result<(), PublicationFailure>
    where
        F: FnMut(&mut MemoryPager, usize) -> Result<()>,
    {
        let mut txns: Vec<(Vec<(u32, Vec<u8>)>, Vec<BlobManifestDelta>)> = Vec::with_capacity(count);
        for index in 0..count {
            self.inner.clear_dirty();
            if let Err(error) = mutate(&mut self.inner, index) {
                let mut failure = PublicationFailure { error, may_be_durable: false };
                if self.rescan_durable_prefix().is_err() {
                    failure.may_be_durable = true;
                }
                return Err(failure);
            }
            txns.push((self.inner.take_dirty_pages(), blob_refs.get(index).cloned().unwrap_or_default()));
        }
        if txns.iter().any(|(pages, refs)| !pages.is_empty() || !refs.is_empty()) {
            self.delta_batches += 1;
        }
        self.try_publish_txns(txns)
    }

    /// Run the durability barrier for a non-empty group, then mirror it.
    fn publish_txns(
        &mut self,
        txns: &[(&[(u32, Vec<u8>)], &[BlobManifestDelta])],
    ) -> std::result::Result<(), PublicationFailure> {
        if self.wal_enabled {
            // Opening the writer touches no frame bytes, so a failure here is
            // always a publication that landed nothing.
            self.ensure_wal().map_err(|error| PublicationFailure { error, may_be_durable: false })?;
            if let Some(wal) = self.wal.as_mut() {
                // The writer's own byte count is the journal length the last
                // successful barrier confirmed. Anything past it belongs to this
                // attempt, so a length that moved proves the frames cannot be
                // shown to be absent.
                let confirmed_bytes = wal.file_bytes();
                let lsns = match wal.append_commit_group(txns) {
                    Ok(lsns) => lsns,
                    Err(error) => return Err(PublicationFailure { may_be_durable: journal_moved(&self.path, confirmed_bytes), error }),
                };
                self.pending_wal = true;
                let commit_lsn = *lsns.last().expect("a non-empty group yields a commit lsn");
                let wal_bytes = wal.file_bytes();
                let shm_started = Instant::now();
                if let Err(error) = sync_shm_from_commit(&self.path, commit_lsn, wal_bytes) {
                    // The group is already appended and synced: only the mirror
                    // step failed, so the commits are durable while the caller
                    // never received a receipt for them.
                    return Err(PublicationFailure { error, may_be_durable: true });
                }
                self.shm_ns += shm_started.elapsed().as_nanos();
                self.shm_writes += 1;
            }
            Ok(())
        }
        else {
            // No journal: the group is one write batch over the main file.
            // Later items win per page, exactly like replaying their frames.
            let mut merged = std::collections::BTreeMap::new();
            for (pages, _) in txns {
                for (page_id, image) in *pages {
                    merged.insert(*page_id, image.clone());
                }
            }
            self.persist_changed_pages(&merged.into_iter().collect::<Vec<_>>())
        }
    }

    /// User KV put with durability.
    pub fn put_kv(&mut self, key: impl AsRef<[u8]>, value: &[u8]) -> Result<()> {
        self.mutate_with_publish(|inner| RecordTree::open(inner).put(TreeKey::user_record(key), value.to_vec()))
    }

    /// Insert or replace several user KV rows and publish them as one transaction.
    pub fn put_kv_batch(&mut self, rows: Vec<(Vec<u8>, Vec<u8>)>) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let rows = rows.into_iter().map(|(key, value)| (TreeKey::user_record(key), value)).collect();
        self.mutate_with_publish(|inner| RecordTree::open(inner).put_batch(rows))
    }

    /// User KV get.
    pub fn get_kv(&mut self, key: impl AsRef<[u8]>) -> Result<Option<Vec<u8>>> {
        RecordTree::open(&mut self.inner).get(&TreeKey::user_record(key))
    }

    /// Pin a read-only page view of the committed image . The handle
    /// keeps the versions it can name alive; dropping it releases them.
    pub fn page_view(&self) -> PageView {
        self.inner.page_view()
    }

    /// Point read through a pinned view: one root-to-leaf path of the view's
    /// generation, never a materialization of the image.
    pub fn view_get_kv(&self, view: &PageView, key: impl AsRef<[u8]>) -> Result<Option<Vec<u8>>> {
        let mut store = ViewStore::new(&self.inner, view);
        RecordTree::open(&mut store).get(&TreeKey::user_record(key))
    }

    /// Bounded range walk through a pinned view.
    pub fn view_scan_range(&self, view: &PageView, start: impl AsRef<[u8]>, end: Option<&[u8]>, limit: usize) -> Result<Vec<(TreeKey, Vec<u8>)>> {
        let end = end.map(TreeKey::user_record);
        let mut store = ViewStore::new(&self.inner, view);
        RecordTree::open(&mut store).scan_range_limited(&TreeKey::user_record(start), end.as_ref(), limit)
    }

    /// Bytes retained for live page views. Observation surface for the
    /// long-read memory bound .
    pub fn version_bytes(&self) -> usize {
        self.inner.version_bytes()
    }

    /// Configured memory budget in bytes; zero means unlimited.
    pub fn memory_limit(&self) -> u64 {
        self.inner.memory_limit()
    }

    /// Set the pager memory budget in bytes; zero disables it. The caller must
    /// reclaim before accepting a limit below the current usage.
    pub fn set_memory_limit(&mut self, bytes: u64) {
        self.inner.set_memory_limit(bytes);
    }

    /// Current retained page-cache bytes (resident pages, lazy cache, decoded
    /// pages and live-view versions).
    pub fn memory_usage(&self) -> usize {
        self.inner.memory_usage()
    }

    /// Drop clean resident pages and read caches. Only valid once the main file
    /// contains every committed page (after checkpoint or delete-mode publish).
    pub fn evict_clean_pages(&mut self) {
        self.inner.evict_clean_pages();
    }

    /// Main-file page reads performed by this pager's resident image.
    pub fn source_reads(&self) -> u64 {
        self.inner.source_reads()
    }

    /// Enumerate every record-tree cell.
    pub fn scan_kv(&mut self) -> Result<Vec<(TreeKey, Vec<u8>)>> {
        RecordTree::open(&mut self.inner).scan_all()
    }

    /// Enumerate record-tree cells whose user key lies in `[start, end)`.
    pub fn scan_kv_range(&mut self, start: impl AsRef<[u8]>, end: Option<&[u8]>) -> Result<Vec<(TreeKey, Vec<u8>)>> {
        let end = end.map(TreeKey::user_record);
        RecordTree::open(&mut self.inner).scan_range(&TreeKey::user_record(start), end.as_ref())
    }

    /// Enumerate at most `limit` record-tree cells whose user key lies in `[start, end)`.
    ///
    /// Same window and ordering as [`Self::scan_kv_range`]. `limit` bounds the
    /// walk itself, so a first-page scan stops at the leaves the page reaches.
    pub fn scan_kv_range_limited(&mut self, start: impl AsRef<[u8]>, end: Option<&[u8]>, limit: usize) -> Result<Vec<(TreeKey, Vec<u8>)>> {
        let end = end.map(TreeKey::user_record);
        RecordTree::open(&mut self.inner).scan_range_limited(&TreeKey::user_record(start), end.as_ref(), limit)
    }

    /// Collect the decoded leaf pages holding user keys in `[start, end)`.
    ///
    /// The returned handles keep the pager's decoded pages alive without copying
    /// a cell, so a read-only caller can decode rows straight out of the page
    /// images it is handed.
    pub fn leaf_pages_range(&mut self, start: impl AsRef<[u8]>, end: Option<&[u8]>) -> Result<Vec<Arc<crate::local_io::pager::DecodedPage>>> {
        let end = end.map(TreeKey::user_record);
        let mut pages = Vec::new();
        RecordTree::open(&mut self.inner).collect_leaf_pages(&TreeKey::user_record(start), end.as_ref(), &mut pages)?;
        Ok(pages)
    }

    /// User KV delete.
    pub fn delete_kv(&mut self, key: impl AsRef<[u8]>) -> Result<bool> {
        self.inner.clear_dirty();
        let deleted = RecordTree::open(&mut self.inner).delete(&TreeKey::user_record(key))?;
        if deleted {
            let changed = self.inner.take_dirty_pages();
            self.try_publish(changed, &[])?;
        }
        Ok(deleted)
    }

    /// Close the append writer, carrying its cumulative counters into the
    /// pager-level total so measurement survives reopen, checkpoint and freeze.
    fn retire_wal(&mut self) {
        if let Some(wal) = self.wal.take() {
            let stats = wal.write_stats();
            self.wal_total.commits += stats.commits;
            self.wal_total.frames += stats.frames;
            self.wal_total.page_images += stats.page_images;
            self.wal_total.appended_bytes += stats.appended_bytes;
            self.wal_total.encode_ns += stats.encode_ns;
            self.wal_total.append_ns += stats.append_ns;
            self.wal_total.sync_ns += stats.sync_ns;
            self.wal_total.fsyncs += stats.fsyncs;
        }
    }

    /// Fold WAL into the main file and truncate the sidecar.
    ///
    /// Order matters: data pages, then the page 0 header with the new checkpoint
    /// LSN, then record truncation. A crash before the header commit leaves the
    /// WAL replayable. A crash after it leaves only records at or below the
    /// checkpoint LSN, which recovery skips.
    pub fn checkpoint(&mut self) -> Result<()> {
        self.commit_checkpoint_pages()?;
        if self.wal_enabled {
            self.retire_wal();
            self.recovered_wal = None;
            let wal_path = wal_sidecar_path(&self.path);
            if wal_path.exists() {
                truncate_wal_records(&wal_path)?;
                std::fs::remove_file(&wal_path)?;
            }
            self.pending_wal = false;
            let shm_path = shm_sidecar_path(&self.path);
            if shm_path.exists() {
                std::fs::remove_file(shm_path)?;
            }
        }
        if self.inner.memory_limit() > 0 {
            self.inner.evict_clean_pages();
        }
        Ok(())
    }

    /// Persist pages and the page 0 checkpoint slot without truncating the WAL.
    fn commit_checkpoint_pages(&mut self) -> Result<u64> {
        let wal_path = wal_sidecar_path(&self.path);
        if self.wal_enabled && wal_path.exists() {
            truncate_wal_torn_tail(&wal_path)?;
            if let Some(wal) = self.wal.as_mut() {
                wal.refresh_file_bytes()?;
            }
        }
        let checkpoint_lsn = self.committed_wal_tail_lsn()?;
        self.persist_data_pages()?;
        self.inner.bump_checkpoint_slot(checkpoint_lsn)?;
        self.persist_page0()?;
        Ok(checkpoint_lsn)
    }

    /// Whether the `-wal` sidecar holds appended frames that are not yet folded
    /// into the main file. Cheap: it reads the writer's own byte counter.
    pub fn has_pending_wal(&self) -> bool {
        self.wal_enabled && self.pending_wal
    }

    /// Enable `YYWL` v0 journaling for subsequent mutations.
    pub fn enable_wal(&mut self) -> Result<()> {
        self.wal_enabled = true;
        self.ensure_wal()?;
        Ok(())
    }

    /// Checkpoint and stop writing WAL frames.
    pub fn disable_wal(&mut self) -> Result<()> {
        if !self.wal_enabled {
            return Ok(());
        }
        self.persist_all()?;
        let wal_path = wal_sidecar_path(&self.path);
        if wal_path.exists() {
            std::fs::remove_file(wal_path)?;
        }
        let shm_path = shm_sidecar_path(&self.path);
        if shm_path.exists() {
            std::fs::remove_file(shm_path)?;
        }
        self.retire_wal();
        self.recovered_wal = None;
        self.pending_wal = false;
        self.wal_enabled = false;
        if self.inner.memory_limit() > 0 {
            self.inner.evict_clean_pages();
        }
        Ok(())
    }

    fn ensure_wal(&mut self) -> Result<()> {
        if self.wal_enabled && self.wal.is_none() {
            let header = self.inner.header()?;
            let wal_path = wal_sidecar_path(&self.path);
            let mut writer = Some(match self.recovered_wal.take() {
                // Recovery already scanned and validated this sidecar, and it
                // wrote the `-shm` mirror for the same tail, so the writer
                // continues from those values instead of re-reading the file.
                Some(recovered) => WalWriter::open_recovered(
                    &wal_path,
                    header.slot.database_id,
                    header.slot.checkpoint_lsn,
                    recovered.tail_lsn,
                    recovered.next_txid,
                    recovered.file_bytes,
                )?,
                None => {
                    let writer = WalWriter::open(&wal_path, header.slot.database_id, header.slot.checkpoint_lsn)?;
                    sync_shm_from_wal(&self.path, &wal_path)?;
                    writer
                }
            });
            if let Some(wal) = writer.as_mut() {
                if self.fail_syncs > 0 {
                    wal.test_fail_next_syncs(self.fail_syncs);
                    self.fail_syncs = 0;
                }
                if self.sync_delay_ms > 0 {
                    wal.test_set_sync_delay(self.sync_delay_ms);
                }
            }
            self.wal = writer;
        }
        Ok(())
    }

    /// Fail the next `count` durability barriers on this pager's writer.
    /// Measurement harness only: it models the sync that fails after the
    /// frames were handed to the journal, the exact window the freeze-and-
    /// recover contract must survive. The count is consumed once: it lands on
    /// the live writer when there is one, otherwise it is carried onto the
    /// next writer the pager opens.
    #[doc(hidden)]
    pub fn test_fail_next_wal_syncs(&mut self, count: usize) {
        if let Some(wal) = self.wal.as_mut() {
            wal.test_fail_next_syncs(count);
        }
        else {
            self.fail_syncs = count;
        }
    }

    /// Delay every durability barrier by `ms`. Measurement harness only.
    #[doc(hidden)]
    pub fn test_set_wal_sync_delay(&mut self, ms: u64) {
        self.sync_delay_ms = ms;
        if let Some(wal) = self.wal.as_mut() {
            wal.test_set_sync_delay(ms);
        }
    }

    /// Write the changed page images under one handle and one durability barrier.
    ///
    /// Opening, seeking and syncing per page turned every commit into one fsync
    /// per touched page. The pages of a single commit share one barrier anyway,
    /// so one handle publishes the whole set.
    ///
    /// Pages are overwritten in place, so a length comparison cannot prove an
    /// aborted write absent here. The observable that can is the first mutating
    /// syscall: before it nothing landed, after it the image may have.
    fn persist_changed_pages(&self, changed: &[(u32, Vec<u8>)]) -> std::result::Result<(), PublicationFailure> {
        let mut file = match OpenOptions::new().create(true).read(true).write(true).truncate(false).open(&self.path) {
            Ok(file) => file,
            Err(error) => return Err(PublicationFailure { error: Error::Io(error), may_be_durable: false }),
        };
        let mut handed_bytes = false;
        let published: Result<()> = (|| {
            let last_page = changed.iter().map(|(page_id, _)| *page_id).max().unwrap_or(0);
            let needed = (u64::from(last_page) + 1) * PAGE_SIZE as u64;
            if file.metadata()?.len() < needed {
                handed_bytes = true;
                file.set_len(needed)?;
            }
            for (page_id, image) in changed {
                if image.len() != PAGE_SIZE {
                    return Err(Error::Corrupt("page image wrong size"));
                }
                handed_bytes = true;
                file.seek(SeekFrom::Start(u64::from(*page_id) * PAGE_SIZE as u64))?;
                file.write_all(image)?;
            }
            file.sync_all()?;
            Ok(())
        })();
        published.map_err(|error| PublicationFailure { error, may_be_durable: handed_bytes })
    }

    /// Cumulative publication counters since the pager was opened.
    ///
    /// Not part of the storage contract: callers use these numbers to attribute
    /// write cost between frame encoding, the durability barrier and the shm
    /// mirror. They never change publication behavior.
    pub fn publish_stats(&self) -> PublishStats {
        let live = self.wal.as_ref().map(WalWriter::write_stats).unwrap_or_default();
        let total = self.wal_total;
        PublishStats {
            wal: WalWriteStats {
                commits: total.commits + live.commits,
                frames: total.frames + live.frames,
                page_images: total.page_images + live.page_images,
                appended_bytes: total.appended_bytes + live.appended_bytes,
                encode_ns: total.encode_ns + live.encode_ns,
                append_ns: total.append_ns + live.append_ns,
                sync_ns: total.sync_ns + live.sync_ns,
                fsyncs: total.fsyncs + live.fsyncs,
            },
            shm_writes: self.shm_writes,
            shm_ns: self.shm_ns,
            delta_batches: self.delta_batches,
        }
    }

    fn committed_wal_tail_lsn(&self) -> Result<u64> {
        let header_lsn = self.inner.header()?.slot.checkpoint_lsn;
        let wal_path = wal_sidecar_path(&self.path);
        if !wal_path.exists() {
            return Ok(header_lsn);
        }
        Ok(committed_tail_lsn(&read_wal_file(&wal_path)?).max(header_lsn))
    }

    /// Run startup recovery: truncate a torn tail, replay complete committed
    /// frames above the checkpoint LSN and publish the sidecar status.
    ///
    /// A checksum, length or LSN failure aborts recovery with a structured
    /// [`crate::WalRecordError`] instead of silently skipping damaged records.
    /// Running this twice yields the same data and drops no further bytes.
    pub fn recover(&mut self) -> Result<RecoveryReport> {
        let prefix = self.rescan_durable_prefix()?;
        if prefix.sidecar_present {
            sync_shm_from_commit(&self.path, prefix.committed_tail_lsn, prefix.file_bytes)?;
        }
        Ok(prefix.report)
    }

    /// Re-establish the durable committed prefix as the only state writes build
    /// on: drop the journal's torn tail, reload the main-file image and replay
    /// every complete committed transaction above the checkpoint LSN.
    ///
    /// The append writer is closed so the next publication continues from the
    /// confirmed tail instead of a handle poisoned by the failed attempt. The
    /// `-shm` mirror is deliberately not written here: recovery of the durable
    /// prefix must not depend on a mirror that a frozen publication could not
    /// reach either.
    fn rescan_durable_prefix(&mut self) -> Result<DurablePrefix> {
        let wal_path = wal_sidecar_path(&self.path);
        self.retire_wal();
        self.recovered_wal = None;
        self.pending_wal = false;
        // A realignment rebuilds the resident image from the durable prefix.
        // Pinned page views must keep reading the generations they pinned, so
        // the generation counter and the versions live views can still name
        // carry across the reload .
        let committed_gen = self.inner.committed_gen();
        let carried = self.inner.take_versions_for_live();
        let live = self.inner.live_views();
        let memory_limit = self.inner.memory_limit();
        self.inner = open_main_file(&self.path)?;
        self.inner.attach_live_views(live);
        self.inner.restore_after_realign(committed_gen, carried);
        self.database_id = self.inner.header()?.slot.database_id;
        if !wal_path.exists() {
            self.inner.set_memory_limit(memory_limit);
            self.last_recovery = RecoveryReport::default();
            return Ok(DurablePrefix { report: self.last_recovery, committed_tail_lsn: 0, file_bytes: 0, sidecar_present: false });
        }
        let dropped_torn_bytes = truncate_wal_torn_tail(&wal_path)? as u64;
        let wal = read_wal_file(&wal_path)?;
        let checkpoint_lsn = self.inner.header()?.slot.checkpoint_lsn;
        let frames_after_checkpoint = wal.frames.iter().filter(|frame| frame.frame_lsn > checkpoint_lsn).count();
        // Replay only the pages named by committed frames above the checkpoint.
        // Pages that never changed since the checkpoint stay in the main file
        // and are read on demand by `MainFileSource`.
        let mut pages = std::collections::BTreeMap::new();
        replay_wal_pages_after(&wal, checkpoint_lsn, &mut pages)?;
        for (page_id, image) in pages {
            // Replayed frames are the durable prefix, not an in-flight round.
            self.inner.put_page_durable(page_id, image)?;
        }
        let file_bytes = std::fs::metadata(&wal_path).map(|meta| meta.len()).unwrap_or(0);
        let tail_lsn = wal.frames.iter().map(|frame| frame.frame_lsn).max().unwrap_or(0);
        let next_txid = wal.frames.iter().filter(|frame| frame.frame_type == FRAME_TXN_BEGIN).count() as u64 + 1;
        self.recovered_wal = Some(RecoveredWal { tail_lsn, next_txid, file_bytes });
        self.inner.set_memory_limit(memory_limit);
        self.pending_wal = !wal.frames.is_empty();
        let committed_tail_lsn = committed_tail_lsn(&wal);
        self.last_recovery = RecoveryReport {
            dropped_torn_bytes,
            frames: wal.frames.len(),
            frames_after_checkpoint,
            committed_transactions: committed_transactions(&wal),
            committed_lsn: committed_tail_lsn.max(checkpoint_lsn),
        };
        Ok(DurablePrefix { report: self.last_recovery, committed_tail_lsn, file_bytes, sidecar_present: true })
    }

    /// Report from the most recent recovery pass.
    pub fn last_recovery(&self) -> RecoveryReport {
        self.last_recovery
    }

    fn persist_all(&self) -> Result<()> {
        self.persist_data_pages()?;
        self.persist_page0()?;
        Ok(())
    }

    fn persist_data_pages(&self) -> Result<()> {
        let pages: Vec<(u32, Vec<u8>)> =
            self.inner.resident_pages_snapshot().into_iter().filter(|(page_id, _)| *page_id != 0).collect();
        if pages.is_empty() {
            return Ok(());
        }
        // One handle, one durability barrier. Opening, seeking and syncing per
        // page turned a checkpoint into one fsync per page, which is the
        // difference between a few milliseconds and several seconds.
        let mut file = OpenOptions::new().create(true).read(true).write(true).truncate(false).open(&self.path)?;
        let last_page = pages.iter().map(|(page_id, _)| *page_id).max().unwrap_or(0);
        let needed = (u64::from(last_page) + 1) * PAGE_SIZE as u64;
        if file.metadata()?.len() < needed {
            file.set_len(needed)?;
        }
        for (page_id, image) in &pages {
            if image.len() != PAGE_SIZE {
                return Err(Error::Corrupt("page image wrong size"));
            }
            file.seek(SeekFrom::Start(u64::from(*page_id) * PAGE_SIZE as u64))?;
            file.write_all(image)?;
        }
        file.sync_all()?;
        self.inner.grow_source_pages(last_page.saturating_add(1));
        Ok(())
    }

    fn persist_page0(&self) -> Result<()> {
        let page0 = self.inner.get_page(0)?.ok_or(Error::Corrupt("missing page0"))?;
        self.write_page_to_file(0, &page0)?;
        Ok(())
    }

    /// Persist data pages and bump the in-memory header without writing page 0.
    #[doc(hidden)]
    pub fn simulate_checkpoint_crash_before_header_commit(&mut self) -> Result<()> {
        let checkpoint_lsn = self.committed_wal_tail_lsn()?;
        self.persist_data_pages()?;
        self.inner.bump_checkpoint_slot(checkpoint_lsn)?;
        Ok(())
    }

    /// Simulate a crash after the checkpoint header commit but before WAL truncation.
    #[doc(hidden)]
    pub fn simulate_checkpoint_crash_after_header_commit(&mut self) -> Result<()> {
        self.commit_checkpoint_pages()?;
        Ok(())
    }

    /// Write page 0 with a torn inactive header slot checksum.
    #[doc(hidden)]
    pub fn simulate_checkpoint_crash_corrupt_inactive_header(&mut self) -> Result<()> {
        let checkpoint_lsn = self.committed_wal_tail_lsn()?;
        let header_before = self.inner.header()?;
        let inactive_offset = inactive_slot_offset(slot_offset_for_kind(header_before.slot.slot_kind));
        self.persist_data_pages()?;
        self.inner.bump_checkpoint_slot(checkpoint_lsn)?;
        let page0 = self.inner.get_page(0)?.ok_or(Error::Corrupt("missing page0"))?.clone();
        let mut image = page0;
        corrupt_header_slot_checksum(&mut image, inactive_offset)?;
        self.write_page_to_file(0, &image)?;
        Ok(())
    }

    fn write_page_to_file(&self, page_id: u32, image: &[u8]) -> Result<()> {
        if image.len() != PAGE_SIZE {
            return Err(Error::Corrupt("page image wrong size"));
        }
        let offset = u64::from(page_id) * u64::try_from(PAGE_SIZE).unwrap_or(u64::MAX);
        let mut file = OpenOptions::new().create(true).read(true).write(true).truncate(false).open(&self.path)?;
        let needed = offset + PAGE_SIZE as u64;
        if file.metadata()?.len() < needed {
            file.set_len(needed)?;
        }
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(image)?;
        file.sync_all()?;
        Ok(())
    }
}

impl PageStore for FilePager {
    fn header(&self) -> Result<DatabaseHeader> {
        self.inner.header()
    }

    fn get_page(&self, page_id: u32) -> Result<Option<Vec<u8>>> {
        self.inner.get_page(page_id)
    }

    fn put_page(&mut self, page_id: u32, image: Vec<u8>) -> Result<()> {
        self.inner.put_page(page_id, image)
    }

    fn alloc_page_id(&mut self) -> Result<u32> {
        self.inner.alloc_page_id()
    }

    fn set_record_root(&mut self, page_id: u32) -> Result<()> {
        self.inner.set_record_root(page_id)
    }

    fn decoded_page(&self, page_id: u32) -> Option<std::sync::Arc<crate::local_io::pager::DecodedPage>> {
        self.inner.decoded_page(page_id)
    }

    fn store_decoded_page(&mut self, page_id: u32, page: std::sync::Arc<crate::local_io::pager::DecodedPage>) {
        self.inner.store_decoded_page(page_id, page);
    }
}

/// Whether the `-wal` sidecar moved past the length the writer last confirmed.
///
/// The journal is append-only, so an unchanged length proves an aborted append
/// wrote nothing, while any movement — a partial frame or a synced one the
/// barrier then failed to acknowledge — proves nothing about its contents.
fn journal_moved(main: &Path, confirmed_bytes: u64) -> bool {
    std::fs::metadata(wal_sidecar_path(main)).map(|meta| meta.len()).unwrap_or(0) != confirmed_bytes
}

/// Load a `MemoryPager` from a contiguous `YDPG` main-file byte image.
pub fn memory_pager_from_main_bytes(bytes: &[u8]) -> Result<MemoryPager> {
    load_main_bytes(bytes)
}

/// Serialize a `MemoryPager` into a contiguous `YDPG` main-file byte image.
pub fn main_bytes_from_memory_pager(pager: &MemoryPager) -> Result<Vec<u8>> {
    let snapshot = pager.pages_snapshot()?;
    if snapshot.is_empty() {
        return Err(Error::Corrupt("memory pager has no pages"));
    }
    let max_id = snapshot.keys().max().copied().unwrap_or(0);
    let page_count = max_id as usize + 1;
    let mut out = vec![0_u8; page_count * PAGE_SIZE];
    for page_id in 0..=max_id {
        let image = snapshot.get(&page_id).ok_or(Error::Corrupt("memory pager page gap"))?;
        let start = page_id as usize * PAGE_SIZE;
        out[start..start + PAGE_SIZE].copy_from_slice(image);
    }
    Ok(out)
}

/// Open a `YDPG` main file and keep its remaining pages readable on demand.
///
/// Only page 0 is read up front, so a reopen does not copy every page into the
/// resident map. Reads pull the page they touch through [`MainFileSource`].
fn open_main_file(path: &Path) -> Result<MemoryPager> {
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    if len < PAGE_SIZE as u64 {
        return Err(Error::Corrupt("main file too short"));
    }
    if len % PAGE_SIZE as u64 != 0 {
        return Err(Error::Corrupt("main file length is not page aligned"));
    }
    let page_count = (len / PAGE_SIZE as u64) as u32;
    let mut page0 = vec![0_u8; PAGE_SIZE];
    (&file).read_exact(&mut page0)?;
    if page0.get(0..5) != Some(PAGE_MAGIC.as_slice()) {
        return Err(Error::Unsupported("main file is not YDPG format v0"));
    }
    parse_page0_checked(&page0)?;
    let mut pager = MemoryPager::default();
    // The loaded page 0 is the durable base image, generation 0.
    pager.put_page_durable(0, page0)?;
    pager.attach_source(Arc::new(MainFileSource::new(file, page_count)));
    Ok(pager)
}

fn load_main_bytes(bytes: &[u8]) -> Result<MemoryPager> {
    if bytes.len() < PAGE_SIZE {
        return Err(Error::Corrupt("main file too short"));
    }
    if bytes.get(0..5) != Some(PAGE_MAGIC.as_slice()) {
        return Err(Error::Unsupported("main file is not YDPG format v0"));
    }
    parse_page0_checked(&bytes[0..PAGE_SIZE])?;
    let page_count = bytes.len() / PAGE_SIZE;
    let mut pager = MemoryPager::default();
    for page_id in 0..page_count as u32 {
        let start = page_id as usize * PAGE_SIZE;
        // Whole-image loads are the durable base, not an in-flight round.
        pager.put_page_durable(page_id, bytes[start..start + PAGE_SIZE].to_vec())?;
    }
    Ok(pager)
}

/// Identity a newly created database file is born with.
///
/// The id is written into page 0 and copied into every `YYWL` header, so it is
/// what tells one database image from another: hosts cache decoded state keyed
/// by it, and a shared id would let a stale image pass as the same database.
/// `std` hands out no UUID, so the id mixes the three values that differ for
/// every new file — the creation instant, the process and the canonical path —
/// and then stops changing because the header is durable.
fn fresh_database_id(path: &Path) -> [u8; 16] {
    let created = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let instant = created.min(u64::MAX as u128) as u64;
    let mut id = [0_u8; 16];
    id[0..8].copy_from_slice(&instant.to_le_bytes());
    id[8..12].copy_from_slice(&std::process::id().to_le_bytes());
    id[12..16].copy_from_slice(&crc32c(&path.to_string_lossy().as_bytes()).to_le_bytes());
    id
}
