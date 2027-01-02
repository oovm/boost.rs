//! File-backed database lifecycle: open, snapshot commit, WAL coordination.

use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

use database_formats::yy::{
    yydb::PAGE_MAGIC,
    yywl::{BlobManifestDelta, WAL_MAGIC, parse_wal_recover},
};
use database_types::{Error, Result};

use crate::local_io::{
    file::{FilePager, PublishStats, main_bytes_from_memory_pager, memory_pager_from_main_bytes},
    memory::MemoryPager,
    view::PageView,
    wal_append::RecoveryReport,
};

use crate::local::{
    journal::{JournalMode, wal_path},
    lock::WriterLock,
    snapshot::{
        META_PREFIX, META_PREFIX_TEXT, RecordDelta, RecordWindow, RowWindow, Snapshot, read_snapshot, read_snapshot_windows,
        read_snapshot_windows_at, read_snapshot_windows_with_rows, write_delta, write_snapshot,
    },
};

/// One batched delta publication request: exactly what [`Database::commit_delta`]
/// takes for a single transaction.
#[derive(Debug)]
pub struct DeltaCommit<'a> {
    /// Reserved metadata rows carried with this transaction.
    pub metadata: &'a std::collections::BTreeMap<Vec<u8>, Vec<u8>>,
    /// The exact record change set of this transaction.
    pub delta: &'a RecordDelta,
    /// Blob manifest deltas published with this transaction.
    pub blob_refs: &'a [BlobManifestDelta],
}

/// Default uncheckpointed WAL byte budget before a commit triggers a
/// checkpoint fold. Conservative: one page-image transaction is a page each,
/// so 64 MiB bounds replay cost at reopen while keeping small workloads from
/// ever paying for a fold.
///
/// Measured 2026-11-29 (`tests/local/wal_budget_bench.rs`, release, 6k commits
/// of ~13KiB WAL frames): commit p50/p99 are flat across budgets (1MiB:
/// 1.96ms/3.76ms; 64MiB: 1.95ms/2.95ms; unbounded: 1.96ms/3.20ms), so folding
/// never taxes ordinary commits. A fold's own cost scales with the journal it
/// rewrites — ~18ms at the 1MiB bound (74 folds), ~34ms at 8MiB (9 folds),
/// ~174ms at 64MiB (1 fold) — and 64MiB recorded the best p99 while keeping
/// the fold rarest, which is why it ships as the default; overridable per
/// handle via [`Database::set_wal_budget`].
pub const DEFAULT_WAL_BUDGET_BYTES: u64 = 64 * 1024 * 1024;

/// An open, exclusively locked file-backed database image.
pub struct Database {
    path: PathBuf,
    _writer_lock: WriterLock,
    pager: FilePager,
    journal_mode: JournalMode,
    /// Whether a commit's outcome is still unconfirmed.
    ///
    /// The handle stops accepting writes the moment a publication may have
    /// reached the journal without a receipt, because the next commit would be
    /// built on a prefix that was never confirmed. [`Database::recover`]
    /// re-establishes that prefix and clears the flag.
    frozen: bool,
    /// Uncheckpointed WAL bytes allowed before a confirmed commit folds the
    /// journal synchronously ([`Database::set_wal_budget`]).
    wal_budget: u64,
}

impl Database {
    /// Open (or create) a database file and hold the cross-process writer lock.
    ///
    /// A leftover `YYWL` v0 sidecar is folded into the main file when the caller
    /// asked for `delete` journal mode.
    pub fn open(path: impl AsRef<Path>, journal_mode: JournalMode) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if path.exists() && !file_is_ydpg(&path)? {
            return Err(Error::Corrupt("main file is not YDPG format v0"));
        }
        let mut writer_lock = WriterLock::acquire(&path)?;
        let enable_wal = journal_mode == JournalMode::Wal;
        let pager = if path.exists() && wal_path(&path).exists() {
            let mut pager = FilePager::open(&path, true)?;
            if !enable_wal {
                writer_lock.ensure_persisted()?;
                pager.checkpoint()?;
                pager.disable_wal()?;
            }
            pager
        }
        else {
            FilePager::open(&path, enable_wal)?
        };
        Ok(Self { path, _writer_lock: writer_lock, pager, journal_mode, frozen: false, wal_budget: DEFAULT_WAL_BUDGET_BYTES })
    }

    /// Filesystem path of the main database image.
    pub fn path(&self) -> &Path {
        self.path.as_path()
    }

    /// Identity persisted in the durable page 0 header.
    ///
    /// Written when the file is created and copied into every `YYWL` header, so
    /// it distinguishes one database file from another and lets a host notice
    /// that the image behind a cached view was swapped. It stays the same across
    /// commits, checkpoints, reopens and renames.
    pub fn database_id(&self) -> [u8; 16] {
        self.pager.database_id()
    }

    /// Current journal mode.
    pub fn journal_mode(&self) -> JournalMode {
        self.journal_mode
    }

    /// Fence epoch held by this writer handle.
    pub fn writer_fence(&self) -> u64 {
        self._writer_lock.fence()
    }

    /// Switch journal mode, creating or checkpointing sidecars as needed.
    pub fn set_journal_mode(&mut self, mode: JournalMode) -> Result<()> {
        if self.journal_mode == mode {
            return Ok(());
        }
        self.guard_writable()?;
        self.ensure_fence()?;
        match mode {
            JournalMode::Wal => self.pager.enable_wal()?,
            JournalMode::Delete => self.pager.disable_wal()?,
        }
        self.journal_mode = mode;
        Ok(())
    }

    /// Load the current durable snapshot.
    pub fn snapshot(&mut self) -> Result<Snapshot> {
        read_snapshot(&mut self.pager)
    }

    /// Load metadata plus the records inside `windows`, skipping every other
    /// record.
    ///
    /// This is the read-path counterpart of [`Database::snapshot`]: a narrowed
    /// statement only needs the reserved rows and the record-key window its plan
    /// can read, so the record tree never walks the rest of the database.
    pub fn snapshot_windows(&mut self, windows: &[RecordWindow]) -> Result<Snapshot> {
        read_snapshot_windows(&mut self.pager, windows)
    }

    /// Load metadata plus a borrowed row view of the records inside `windows`.
    ///
    /// This is the read-only counterpart of [`Database::snapshot_windows`]:
    /// metadata is still decoded into owned rows, but the record rows stay in the
    /// decoded page images the windows reach. The returned [`RowWindow`] owns
    /// those page handles, so the borrow lasts exactly as long as the caller
    /// keeps it alive.
    pub fn snapshot_windows_with_rows(&mut self, windows: &[RecordWindow]) -> Result<(Snapshot, RowWindow)> {
        read_snapshot_windows_with_rows(&mut self.pager, windows)
    }

    /// Read one record by exact name.
    ///
    /// The record tree descends to the leaf that holds `name`, so the cost is one
    /// root-to-leaf path regardless of how many records the image carries.
    /// Reserved `__yydb/meta/` rows are not records and are never returned.
    pub fn get_record(&mut self, name: &str) -> Result<Option<Vec<u8>>> {
        if name.starts_with(META_PREFIX_TEXT) {
            return Ok(None);
        }
        self.pager.get_kv(name)
    }

    /// Pin a read-only page view of the committed image .
    ///
    /// The handle carries the base file generation, the WAL visibility upper
    /// bound that generation passed under, and the page-number version index the
    /// pager retains while the view lives. Reads through it never materialize
    /// the image and keep seeing the pinned content across later commits and
    /// across checkpoints that overwrite the main file.
    pub fn page_view(&self) -> PageView {
        self.pager.page_view()
    }

    /// Load a snapshot pinned to one page-view generation .
    ///
    /// The read-only counterpart of [`Database::snapshot_windows`]: every page
    /// resolves through the view's generation, so the snapshot is exactly the
    /// image the handle pinned, and no later publish can move what it reads.
    pub fn view_snapshot_windows(&self, view: &PageView, windows: &[RecordWindow]) -> Result<Snapshot> {
        read_snapshot_windows_at(&self.pager, view, windows)
    }

    /// Point read through a pinned page view.
    pub fn view_get_record(&self, view: &PageView, name: &str) -> Result<Option<Vec<u8>>> {
        if name.starts_with(META_PREFIX_TEXT) {
            return Ok(None);
        }
        self.pager.view_get_kv(view, name)
    }

    /// Bounded range walk through a pinned page view, same window and skip
    /// semantics as [`Database::scan_records`] but reading the view's generation.
    pub fn view_scan_records(&self, view: &PageView, start: &str, end: Option<&str>, limit: usize) -> Result<Vec<(String, Vec<u8>)>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut want = limit;
        let mut cursor = start.to_owned();
        loop {
            let batch = self.pager.view_scan_range(view, &cursor, end.map(str::as_bytes), want)?;
            let fetched = batch.len();
            let mut skipped = 0_usize;
            let mut out = Vec::with_capacity(fetched);
            let mut last_key: Option<String> = None;
            for (index, (key, value)) in batch.into_iter().enumerate() {
                let is_last = index + 1 == fetched;
                if key.encoded.starts_with(META_PREFIX) {
                    skipped += 1;
                    if is_last {
                        last_key = Some(String::from_utf8(key.encoded).map_err(|_| Error::Corrupt("record key is not UTF-8"))?);
                    }
                    continue;
                }
                let name = String::from_utf8(key.encoded).map_err(|_| Error::Corrupt("record key is not UTF-8"))?;
                if is_last {
                    last_key = Some(name.clone());
                }
                out.push((name, value));
            }
            if out.len() >= limit || fetched < want || skipped == 0 {
                out.truncate(limit);
                return Ok(out);
            }
            let last_key = match last_key {
                Some(last_key) => last_key,
                None => {
                    out.truncate(limit);
                    return Ok(out);
                }
            };
            cursor = format!("{last_key}\0");
            want = want.saturating_add(skipped);
        }
    }

    /// Bytes retained for live page views (long-read memory bound surface).
    pub fn version_bytes(&self) -> usize {
        self.pager.version_bytes()
    }

    /// Main-file page reads performed since open (read amplification surface).
    pub fn source_reads(&self) -> u64 {
        self.pager.source_reads()
    }

    /// Read one row by its exact key, including reserved `__yydb/meta/` rows.
    ///
    /// [`Database::get_record`] deliberately hides metadata; this is the
    /// engine-side accessor for the opposite need: the metadata cache is keyed
    /// by the commit-sequence row alone, and walking the whole metadata window
    /// just to check that one row costs more than the statements that follow.
    pub fn get_meta(&mut self, name: &str) -> Result<Option<Vec<u8>>> {
        self.pager.get_kv(name)
    }

    /// Read at most `limit` records whose names lie in `[start, end)`.
    ///
    /// Same ordering and window as [`Database::snapshot_windows`], but the walk
    /// stops once `limit` rows are collected, so a page of results costs a
    /// root-to-leaf path plus the leaves it actually covers. Reserved
    /// `__yydb/meta/` rows are not records: they are skipped exactly like the
    /// snapshot decoder skips them, and the window is walked further to still
    /// return `limit` records.
    ///
    /// Every widening step advances the cursor past the rows it already
    /// inspected, so a window whose visible rows are fewer than `limit` ends
    /// instead of re-reading the same reserved rows forever.
    pub fn scan_records(&mut self, start: &str, end: Option<&str>, limit: usize) -> Result<Vec<(String, Vec<u8>)>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut want = limit;
        let mut cursor = start.to_owned();
        loop {
            let batch = self.pager.scan_kv_range_limited(&cursor, end.map(str::as_bytes), want)?;
            let fetched = batch.len();
            let mut skipped = 0_usize;
            let mut out = Vec::with_capacity(fetched);
            let mut last_key: Option<String> = None;
            for (index, (key, value)) in batch.into_iter().enumerate() {
                let is_last = index + 1 == fetched;
                if key.encoded.starts_with(META_PREFIX) {
                    skipped += 1;
                    if is_last {
                        last_key = Some(String::from_utf8(key.encoded).map_err(|_| Error::Corrupt("record key is not UTF-8"))?);
                    }
                    continue;
                }
                let name = String::from_utf8(key.encoded).map_err(|_| Error::Corrupt("record key is not UTF-8"))?;
                if is_last {
                    last_key = Some(name.clone());
                }
                out.push((name, value));
            }
            if out.len() >= limit || fetched < want || skipped == 0 {
                out.truncate(limit);
                return Ok(out);
            }
            let last_key = match last_key {
                Some(last_key) => last_key,
                None => {
                    out.truncate(limit);
                    return Ok(out);
                }
            };
            // The range is inclusive at the lower bound, so step past the last
            // inspected key instead of scanning that same window again.
            cursor = format!("{last_key}\0");
            want = want.saturating_add(skipped);
        }
    }

    /// Cumulative publication counters for this database handle.
    ///
    /// Measurement surface: frame counts, durability barriers and time spent in
    /// each publication stage. Reading them never alters publication behavior.
    pub fn publish_stats(&self) -> PublishStats {
        self.pager.publish_stats()
    }

    /// Commit a snapshot, publishing `blob_refs` into the WAL transaction when set.
    ///
    /// A publication that provably landed nothing keeps the handle usable, so
    /// the same commit may be retried. A publication whose frames may have
    /// reached the journal freezes it and reports
    /// [`Error::CommitUnconfirmed`](database_types::Error::CommitUnconfirmed):
    /// the caller must run [`Database::recover`] before any further write.
    pub fn commit(&mut self, snapshot: &Snapshot, blob_refs: &[BlobManifestDelta]) -> Result<()> {
        self.guard_writable()?;
        self.ensure_fence()?;
        let result = self.publish(|inner| write_snapshot(inner, snapshot), blob_refs);
        if result.is_ok() {
            self.enforce_wal_budget();
        }
        result
    }

    /// Commit a caller-supplied [`RecordDelta`] instead of scanning for changes.
    ///
    /// The delta carries exactly the records the statement touched, so publishing
    /// never walks the record tree to discover what changed. Durability follows
    /// the same freeze rule as [`Database::commit`]. This is the single-transaction
    /// form of [`Database::commit_deltas`]: a group of one through the same pipeline.
    pub fn commit_delta(
        &mut self,
        metadata: &std::collections::BTreeMap<Vec<u8>, Vec<u8>>,
        delta: &RecordDelta,
        blob_refs: &[BlobManifestDelta],
    ) -> Result<()> {
        self.commit_deltas(&[DeltaCommit { metadata, delta, blob_refs }])
    }

    /// Publish several transactions under one durability barrier (group commit).
    ///
    /// Each transaction appends its own commit frames in list order — the v0
    /// journal keeps one independent commit frame per transaction — and the
    /// pager runs a single fsync barrier for the whole group, then mirrors it
    /// once into `-shm`. The group is all-or-nothing: a barrier failure (or any
    /// unconfirmed outcome) reports [`Error::CommitUnconfirmed`] for the entire
    /// batch and publishes nothing visible, because the resident image is
    /// realigned to the durable committed prefix and the handle freezes until
    /// [`Database::recover`] runs. A one-element group behaves exactly like
    /// [`Database::commit_delta`]: same frames, same barrier, same freeze rule.
    pub fn commit_deltas(&mut self, deltas: &[DeltaCommit<'_>]) -> Result<()> {
        self.guard_writable()?;
        self.ensure_fence()?;
        self.prepare_memory_headroom();
        let blob_refs: Vec<Vec<BlobManifestDelta>> = deltas.iter().map(|item| item.blob_refs.to_vec()).collect();
        let result = self
            .pager
            .try_publish_delta_batch(deltas.len(), &blob_refs, |inner, index| write_delta(inner, deltas[index].metadata, deltas[index].delta))
            .map_err(|failure| match failure {
                failure if failure.may_be_durable => self.freeze(),
                failure => failure.error,
            });
        if result.is_ok() {
            self.enforce_wal_budget();
            self.enforce_memory_budget();
        }
        result
    }

    /// Set the pager working-set memory budget in bytes; zero disables it.
    ///
    /// The budget covers resident page images, the lazy read cache, decoded
    /// page cache, live-view versions and query windows/scans inside storage.
    /// Setting a limit below the current unavoidable footprint reclaims clean
    /// pages and read caches first; if the footprint still does not fit, the
    /// previous limit is restored and [`Error::MemoryBudgetExceeded`] is
    /// returned.
    pub fn set_memory_budget(&mut self, bytes: u64) -> Result<()> {
        if bytes == 0 {
            self.pager.set_memory_limit(0);
            return Ok(());
        }
        let previous = self.pager.memory_limit();
        self.pager.set_memory_limit(bytes);
        let reclaim = if self.pager.memory_usage() as u64 > bytes {
            self.reclaim_memory()
        } else {
            Ok(())
        };
        let used = self.pager.memory_usage() as u64;
        if used > bytes {
            self.pager.set_memory_limit(previous);
            return Err(Error::MemoryBudgetExceeded {
                limit_bytes: bytes,
                used_bytes: used,
                requested_bytes: used.saturating_sub(bytes),
            });
        }
        if let Err(error) = reclaim {
            self.pager.set_memory_limit(previous);
            return Err(error);
        }
        Ok(())
    }

    /// Configured pager memory budget, or `None` when unlimited.
    pub fn memory_budget(&self) -> Option<u64> {
        match self.pager.memory_limit() {
            0 => None,
            bytes => Some(bytes),
        }
    }

    /// Bytes currently retained by the pager's resident pages and caches.
    pub fn memory_usage(&self) -> u64 {
        self.pager.memory_usage() as u64
    }

    /// Reclaim clean pages/caches so a large database stays within its budget.
    fn reclaim_memory(&mut self) -> Result<()> {
        if self.frozen {
            return Ok(());
        }
        if self.pager.has_pending_wal() {
            self.pager.checkpoint()?;
        }
        else {
            self.pager.evict_clean_pages();
        }
        Ok(())
    }

    /// Best-effort reclaim before a mutation when the pager is near its budget.
    fn prepare_memory_headroom(&mut self) {
        let limit = self.pager.memory_limit();
        if limit == 0 || self.frozen {
            return;
        }
        let used = self.pager.memory_usage() as u64;
        if used.saturating_mul(2) >= limit {
            let _ = self.reclaim_memory();
        }
    }

    /// Best-effort reclaim after a confirmed commit. A checkpoint failure must
    /// not invert the already-confirmed commit; the next write retries.
    fn enforce_memory_budget(&mut self) {
        let limit = self.pager.memory_limit();
        if limit == 0 || self.frozen {
            return;
        }
        let used = self.pager.memory_usage() as u64;
        if used > limit || used.saturating_mul(2) >= limit {
            let _ = self.reclaim_memory();
        }
    }

    /// Set the uncheckpointed WAL byte budget that triggers a synchronous
    /// checkpoint after a confirmed commit.
    pub fn set_wal_budget(&mut self, bytes: u64) {
        self.wal_budget = bytes;
    }

    /// Current WAL byte budget.
    pub fn wal_budget(&self) -> u64 {
        self.wal_budget
    }

    /// Fold the journal when it grew past the budget.
    ///
    /// Best effort by contract: the commit that triggered the fold is already
    /// confirmed, and a failed checkpoint must never invert it. The WAL simply
    /// stays pending and the next confirmed commit retries the fold, so the
    /// freeze/recover path remains the only way a write outcome changes.
    fn enforce_wal_budget(&mut self) {
        if self.frozen || self.journal_mode != JournalMode::Wal {
            return;
        }
        if self.wal_bytes() > self.wal_budget {
            let _ = self.pager.checkpoint();
        }
    }

    /// Publish one mutation and freeze the handle when its outcome is unknown.
    fn publish<F>(&mut self, mutate: F, blob_refs: &[BlobManifestDelta]) -> Result<()>
    where
        F: FnOnce(&mut MemoryPager) -> Result<()>,
    {
        self.prepare_memory_headroom();
        let result = match self.pager.try_mutate_with_publish_blob_refs(mutate, blob_refs) {
            Ok(()) => Ok(()),
            Err(failure) if failure.may_be_durable => Err(self.freeze()),
            Err(failure) => Err(failure.error),
        };
        if result.is_ok() {
            self.enforce_memory_budget();
        }
        result
    }

    /// Refuse every write path while a commit result is still unconfirmed.
    fn guard_writable(&self) -> Result<()> {
        if self.frozen {
            return Err(self.unconfirmed_error());
        }
        Ok(())
    }

    /// Freeze the handle and build the error that reports why.
    fn freeze(&mut self) -> Error {
        self.frozen = true;
        self.unconfirmed_error()
    }

    fn unconfirmed_error(&self) -> Error {
        Error::CommitUnconfirmed { path: self.path.display().to_string() }
    }

    /// Whether writes are frozen pending recovery of the durable prefix.
    pub fn is_frozen(&self) -> bool {
        self.frozen
    }

    /// Persist the writer fence epoch before the first publication.
    fn ensure_fence(&mut self) -> Result<()> {
        self._writer_lock.ensure_persisted()
    }

    /// Fold WAL frames into the main file.
    ///
    /// A checkpoint publishes every resident page, so it stays refused while a
    /// commit result is unconfirmed: until recovery runs, the resident image is
    /// not known to match any committed prefix.
    pub fn checkpoint(&mut self) -> Result<()> {
        self.guard_writable()?;
        self.ensure_fence()?;
        self.pager.checkpoint()
    }

    /// Whether the WAL sidecar holds frames not yet folded into the main file.
    pub fn has_pending_wal(&self) -> bool {
        self.pager.has_pending_wal()
    }

    /// Re-run WAL recovery.
    ///
    /// `open` already performs one pass. This entry point makes the report
    /// observable and lets callers prove that a second pass neither truncates
    /// more bytes nor changes the recovered snapshot.
    ///
    /// It is also the way out of a frozen handle: the pass rescans the journal,
    /// aligns the resident image to the longest prefix of complete, checksummed
    /// commit frames — which can bring back a transaction that never received a
    /// receipt — and only then clears the freeze. A journal that cannot be
    /// rescanned keeps the handle frozen and reports the damage, because there
    /// is no confirmed prefix to write on top of.
    pub fn recover(&mut self) -> Result<RecoveryReport> {
        match self.pager.recover() {
            Ok(report) => {
                self.frozen = false;
                Ok(report)
            }
            Err(error) => {
                self.frozen = true;
                Err(error)
            }
        }
    }

    /// Committed frame count recorded in the `-wal` sidecar.
    pub fn wal_frame_count(&self) -> Result<u32> {
        let wal = wal_path(&self.path);
        if !wal.exists() {
            return Ok(0);
        }
        let bytes = fs::read(&wal)?;
        if bytes.get(0..5) != Some(WAL_MAGIC.as_slice()) {
            return Err(Error::Corrupt("wal magic mismatch"));
        }
        Ok(parse_wal_recover(&bytes)?.frames.len() as u32)
    }

    /// Uncheckpointed WAL bytes on disk (0 when the sidecar is absent).
    pub fn wal_bytes(&self) -> u64 {
        fs::metadata(wal_path(&self.path)).map(|meta| meta.len()).unwrap_or(0)
    }

    /// Fail the next `count` durability barriers. Measurement harness only:
    /// it models the fsync that fails after the frames were handed to the
    /// journal, the window the freeze-and-recover contract must survive.
    #[doc(hidden)]
    pub fn test_fail_next_wal_syncs(&mut self, count: usize) {
        self.pager.test_fail_next_wal_syncs(count);
    }

    /// Delay every durability barrier by `ms`. Measurement harness only: it
    /// keeps the leader parked inside the barrier so a caller can observe the
    /// grouped window.
    #[doc(hidden)]
    pub fn test_set_wal_sync_delay(&mut self, ms: u64) {
        self.pager.test_set_wal_sync_delay(ms);
    }
}

/// True when `path` exists and begins with `YDPG` page magic.
pub fn file_is_ydpg(path: &Path) -> Result<bool> {
    if !path.exists() {
        return Ok(false);
    }
    let mut file = File::open(path)?;
    let mut magic = [0_u8; 5];
    let read = file.read(&mut magic)?;
    Ok(read == PAGE_MAGIC.len() && magic == *PAGE_MAGIC)
}

/// Render a snapshot as a checkpointed in-memory `YDPG` main-file image.
pub fn snapshot_to_main_bytes(snapshot: &Snapshot, database_id: [u8; 16], page_size: u8) -> Result<Vec<u8>> {
    let mut pager = MemoryPager::new_empty(database_id, page_size);
    write_snapshot(&mut pager, snapshot)?;
    main_bytes_from_memory_pager(&pager)
}

/// Read a snapshot from an in-memory `YDPG` main-file image.
pub fn snapshot_from_main_bytes(bytes: &[u8]) -> Result<Snapshot> {
    let mut pager = memory_pager_from_main_bytes(bytes)?;
    read_snapshot(&mut pager)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use database_formats::yy::yywl::wal::parse_wal;

    use super::{Database, DeltaCommit, JournalMode, RecordDelta, wal_path};

    const FRAME_TXN_COMMIT: u8 = 0x04;

    fn temp_db(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("local-group-commit-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("main.ydb")
    }

    fn cleanup(path: &std::path::Path) {
        if let Some(parent) = path.parent() {
            let _ = std::fs::remove_dir_all(parent);
        }
    }

    fn delta(puts: &[(&str, &[u8])]) -> RecordDelta {
        RecordDelta { puts: puts.iter().map(|(key, value)| ((*key).to_string(), value.to_vec())).collect(), deletes: Vec::new() }
    }

    // -----------------------------------------------------------------------
    // page-view contract
    // -----------------------------------------------------------------------

    /// A pinned page view reads the generation it pinned across later commits
    /// and across a checkpoint that overwrites the main file: point reads and
    /// bounded scans resolve through the version index, never the new image.
    #[test]
    fn a_pinned_page_view_reads_its_generation_across_commits_and_checkpoints() {
        let path = temp_db("page-view");
        let mut db = Database::open(&path, JournalMode::Wal).unwrap();
        let keys: Vec<String> = (0..400u32).map(|i| format!("row/{i:04}")).collect();
        let empty = BTreeMap::new();
        let seed: Vec<(String, Vec<u8>)> = keys.iter().map(|key| (key.clone(), b"v0".to_vec())).collect();
        db.commit_delta(&empty, &RecordDelta { puts: seed, deletes: Vec::new() }, &[]).unwrap();
        db.checkpoint().unwrap();

        let view = db.page_view();

        let moved: Vec<(String, Vec<u8>)> = keys.iter().map(|key| (key.clone(), b"v1".to_vec())).collect();
        db.commit_delta(&empty, &RecordDelta { puts: moved, deletes: Vec::new() }, &[]).unwrap();
        // The second checkpoint rewrites the main file with the new pages. The
        // pinned view must keep serving its own generation from the versions.
        db.checkpoint().unwrap();

        assert_eq!(db.view_get_record(&view, "row/0007").unwrap().as_deref(), Some(b"v0".as_slice()), "point read through the view");
        assert_eq!(db.view_get_record(&view, "row/0399").unwrap().as_deref(), Some(b"v0".as_slice()), "last leaf through the view");
        assert_eq!(db.get_record("row/0007").unwrap().as_deref(), Some(b"v1".as_slice()), "the live image moved on");

        let rows = db.view_scan_records(&view, "row/0000", None, 10).unwrap();
        assert_eq!(rows.len(), 10, "bounded scan through the view");
        assert!(rows.iter().all(|(_, value)| value == b"v0"), "a view scan reads the pinned generation");

        // A fresh view pins the new generation and sees the new content.
        let fresh = db.page_view();
        assert_eq!(db.view_get_record(&fresh, "row/0007").unwrap().as_deref(), Some(b"v1".as_slice()));
        drop(fresh);
        drop(view);
        cleanup(&path);
    }

    /// Version retention is bounded by the live views: each pinned generation
    /// keeps one image per page, repeated churn on the same pages does not
    /// grow the index, and releasing the last view drops it entirely.
    #[test]
    fn version_retention_is_bounded_by_live_views() {
        let path = temp_db("page-view-retention");
        let mut db = Database::open(&path, JournalMode::Wal).unwrap();
        let empty = BTreeMap::new();
        db.commit_delta(&empty, &delta(&[("row/a", b"0")]), &[]).unwrap();
        assert_eq!(db.version_bytes(), 0, "no live views: no retained versions");

        let view = db.page_view();
        for i in 0..50u32 {
            db.commit_delta(&empty, &delta(&[("row/a", i.to_string().as_bytes())]), &[]).unwrap();
        }
        let retained = db.version_bytes();
        assert!(retained > 0, "a live view retains the pages its generation names");
        assert!(retained <= 16 * 4096, "one view keeps one image per page, not one per commit: {retained} bytes");
        // The retained image is exactly what the view reads.
        assert_eq!(db.view_get_record(&view, "row/a").unwrap().as_deref(), Some(b"0".as_slice()));

        drop(view);
        db.commit_delta(&empty, &delta(&[("row/b", b"x")]), &[]).unwrap();
        assert_eq!(db.version_bytes(), 0, "releasing the last view drops the version index");
        cleanup(&path);
    }

    /// A cold reopen answers a point read with a root-to-leaf page path, not a
    /// materialization of the image: the main-file reads stay bounded by the
    /// tree depth plus the leaf, however many records the file holds.
    #[test]
    fn a_cold_open_point_read_stays_page_bounded() {
        let path = temp_db("cold-point");
        {
            let mut db = Database::open(&path, JournalMode::Wal).unwrap();
            let empty = BTreeMap::new();
            let rows: Vec<(String, Vec<u8>)> = (0..2_000u32).map(|i| (format!("row/{i:04}"), vec![b'x'; 40])).collect();
            db.commit_delta(&empty, &RecordDelta { puts: rows, deletes: Vec::new() }, &[]).unwrap();
            db.checkpoint().unwrap();
        }
        let mut db = Database::open(&path, JournalMode::Wal).unwrap();
        let before = db.source_reads();
        let value = db.get_record("row/1234").unwrap();
        assert!(value.is_some(), "the record is there");
        let reads = db.source_reads() - before;
        assert!(reads <= 16, "a cold point read must cost a root-to-leaf path, not the page count: {reads} main-file reads");
        drop(db);
        cleanup(&path);
    }

    /// M1: a group appends one independent commit frame per transaction and
    /// runs exactly one durability barrier for the whole batch.
    #[test]
    fn batch_publishes_under_one_barrier_with_independent_commit_frames() {
        let path = temp_db("batch");
        let mut db = Database::open(&path, JournalMode::Wal).unwrap();
        let metadata = BTreeMap::new();
        let first = delta(&[("alpha", b"one")]);
        let second = delta(&[("beta", b"two")]);
        let third = delta(&[("gamma", b"three")]);
        db.commit_deltas(&[
            DeltaCommit { metadata: &metadata, delta: &first, blob_refs: &[] },
            DeltaCommit { metadata: &metadata, delta: &second, blob_refs: &[] },
            DeltaCommit { metadata: &metadata, delta: &third, blob_refs: &[] },
        ])
        .unwrap();
        let stats = db.publish_stats();
        assert_eq!(stats.wal.fsyncs, 1, "one barrier for the whole group");
        assert_eq!(stats.wal.commits, 3);
        assert_eq!(stats.delta_batches, 1);
        let bytes = std::fs::read(wal_path(&path)).unwrap();
        let wal = parse_wal(&bytes).unwrap();
        assert_eq!(wal.frames.iter().filter(|frame| frame.frame_type == FRAME_TXN_COMMIT).count(), 3, "每笔必须保留独立提交帧");
        let snapshot = db.snapshot().unwrap();
        for (key, value) in [("alpha", b"one".as_slice()), ("beta", b"two".as_slice()), ("gamma", b"three".as_slice())] {
            assert_eq!(snapshot.records.get(key).map(Vec::as_slice), Some(value), "{key} must be visible after the group barrier");
        }
        cleanup(&path);
    }

    /// M1: a one-element group is the same pipeline as `commit_delta`, not a
    /// second code path: same barrier count, same visible result.
    #[test]
    fn single_item_batch_behaves_exactly_like_commit_delta() {
        let batched = temp_db("single-batch");
        let direct = temp_db("single-direct");
        let metadata = BTreeMap::new();
        let first = delta(&[("alpha", b"one")]);
        let second = delta(&[("beta", b"two")]);
        let mut db = Database::open(&batched, JournalMode::Wal).unwrap();
        db.commit_deltas(&[DeltaCommit { metadata: &metadata, delta: &first, blob_refs: &[] }]).unwrap();
        db.commit_deltas(&[DeltaCommit { metadata: &metadata, delta: &second, blob_refs: &[] }]).unwrap();
        let mut other = Database::open(&direct, JournalMode::Wal).unwrap();
        other.commit_delta(&metadata, &first, &[]).unwrap();
        other.commit_delta(&metadata, &second, &[]).unwrap();
        let batched_stats = db.publish_stats();
        let direct_stats = other.publish_stats();
        assert_eq!(batched_stats.wal.fsyncs, direct_stats.wal.fsyncs);
        assert_eq!(batched_stats.wal.commits, 2);
        assert_eq!(batched_stats.delta_batches, 2);
        assert_eq!(db.snapshot().unwrap(), other.snapshot().unwrap());
        cleanup(&batched);
        cleanup(&direct);
    }

    /// M1: a failed barrier freezes the handle and reports the whole batch as
    /// unconfirmed; recovery re-opens the pipeline for the same batch.
    #[test]
    fn barrier_failure_freezes_the_whole_batch_until_recovery() {
        let path = temp_db("freeze");
        let mut db = Database::open(&path, JournalMode::Wal).unwrap();
        let metadata = BTreeMap::new();
        let seed = delta(&[("seed", b"s")]);
        db.commit_delta(&metadata, &seed, &[]).unwrap();

        db.test_fail_next_wal_syncs(1);
        let a = delta(&[("alpha", b"one")]);
        let b = delta(&[("beta", b"two")]);
        let batch = [DeltaCommit { metadata: &metadata, delta: &a, blob_refs: &[] }, DeltaCommit { metadata: &metadata, delta: &b, blob_refs: &[] }];
        let error = db.commit_deltas(&batch).unwrap_err();
        assert!(error.is_commit_unconfirmed(), "屏障失败整批结果不明：{error}");
        assert!(db.is_frozen(), "结果不明必须冻结句柄");
        assert!(db.commit_deltas(&batch).unwrap_err().is_commit_unconfirmed(), "冻结期间整批拒单");

        db.recover().unwrap();
        assert!(!db.is_frozen(), "恢复确认前缀后解除冻结");
        db.commit_deltas(&batch).unwrap();
        let snapshot = db.snapshot().unwrap();
        assert_eq!(snapshot.records.get("alpha").map(Vec::as_slice), Some(b"one".as_slice()));
        assert_eq!(snapshot.records.get("beta").map(Vec::as_slice), Some(b"two".as_slice()));
        cleanup(&path);
    }

    /// M3: a confirmed commit past the WAL budget folds the journal
    /// synchronously without inverting the confirmed data.
    #[test]
    fn wal_budget_folds_the_journal_after_confirmed_commits() {
        let path = temp_db("budget");
        let mut db = Database::open(&path, JournalMode::Wal).unwrap();
        db.set_wal_budget(1);
        let metadata = BTreeMap::new();
        let first = delta(&[("alpha", b"one")]);
        db.commit_deltas(&[DeltaCommit { metadata: &metadata, delta: &first, blob_refs: &[] }]).unwrap();
        assert_eq!(db.wal_bytes(), 0, "超预算的已确认提交必须触发同步折叠");
        assert!(!db.has_pending_wal());
        let snapshot = db.snapshot().unwrap();
        assert_eq!(snapshot.records.get("alpha").map(Vec::as_slice), Some(b"one".as_slice()), "折叠不反转已确认数据");

        // 折叠之后管道继续可用。
        let second = delta(&[("beta", b"two")]);
        db.commit_deltas(&[DeltaCommit { metadata: &metadata, delta: &second, blob_refs: &[] }]).unwrap();
        let snapshot = db.snapshot().unwrap();
        assert_eq!(snapshot.records.get("beta").map(Vec::as_slice), Some(b"two".as_slice()));
        cleanup(&path);
    }
}
