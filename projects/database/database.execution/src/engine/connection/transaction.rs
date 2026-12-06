//! Handle-owned transactions and pinned read views .
//!
//! There is no connection-level transaction slot and no cross-session
//! operation lock. [`Connection::begin_write`] returns a [`WriteTxn`] handle
//! that owns its private buffer; [`Connection::read_view`] returns a
//! [`ReadView`] bound to one committed version. `commit` and `rollback`
//! consume the handle, and dropping it without either recovers the private
//! state before the coordinator ever sees it.
//!
//! Commit runs on the group-commit coordinator ([`super::group_commit`]): the
//! first committer leads a group, later arrivals join its bounded queue, the
//! leader validates members in arrival order against "root plus the earlier
//! members' applied images" so a candidate is visible to the members behind
//! it, and the whole group crosses one durability barrier before the merged
//! image is installed and receipts go out . The
//! [`ChangeIndex`](super::ChangeIndex) records which keys each publish
//! changed. A transaction validates its write set by exact value comparison,
//! its observed point reads by value, and its observed ranges against the
//! index, so two transactions writing disjoint keys both commit while
//! same-key writers, delete-then-recreate and range phantoms are rejected. A
//! transaction whose dependencies cannot be named at all (an unprovable
//! operator, a savepoint restore) keeps the whole-image fence.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use crate::engine::{
    Error, Result,
    kv::{lease, retention as ttl},
};
use database_query::local::{PreparedStatement, QueryRow};
use database_types::{CommitSequence, Value};

use super::{Backend, Connection, ReadView, State, TxnBuffer, TxnJournal, ViewSource, WriteTxn};

impl Connection {
    /// Open an explicit write transaction.
    ///
    /// The returned [`WriteTxn`] owns the transaction: its private buffer is
    /// visible only through the handle, concurrent reads on this connection
    /// never observe it, and other write transactions prepare in parallel.
    /// The handle may move to another thread; `commit` and `rollback` consume
    /// it, and dropping it discards the private changes.
    pub fn begin_write(&self) -> Result<WriteTxn> {
        self.guard_session_alive()?;
        let conn = self.session();
        // Join the active set **before** pinning the base. The conflict index
        // is only pruned when no transaction is live, so this ordering is what
        // guarantees every publish newer than our base is still recorded when
        // the commit validates against it . A base read that fails
        // leaves the set exactly as it was.
        conn.active_txns.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // Pin the visibility instant **before** reading the base image, so the
        // clock and the base are same-generation : a record that is
        // alive in the pinned base at the pinned instant stays visible to this
        // transaction's reads, pre-images and commit validation forever, and a
        // commit that slips in between the two reads carries deadlines from a
        // later clock value, so it can never falsely expire a base record.
        let snapshot_now = conn.now();
        // File-backed transactions pin the same page generation as a read
        // view. Only reserved metadata is decoded here; user rows enter the
        // private overlay when a statement names its window. Memory backends
        // already share the complete map and need no page indirection.
        let (base, pages) = if let Backend::File { .. } = conn.backend.as_ref() {
            match conn.open_pinned_view()? {
                Some((view, metadata, sequence)) => {
                    conn.register_txn_base_pages(sequence, std::sync::Arc::clone(&metadata), std::sync::Arc::clone(&view));
                    (metadata, Some(view))
                }
                None => match conn.current_image() {
                    Ok(base) => {
                        let sequence = lease::read_u64_meta(&base.records, lease::META_COMMIT_SEQ);
                        conn.register_txn_base(sequence, std::sync::Arc::clone(&base));
                        (base, None)
                    }
                    Err(error) => {
                        conn.active_txns.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                        return Err(error);
                    }
                },
            }
        }
        else {
            let base = conn.current_image()?;
            let sequence = lease::read_u64_meta(&base.records, lease::META_COMMIT_SEQ);
            conn.register_txn_base(sequence, std::sync::Arc::clone(&base));
            (base, None)
        };
        let state = if pages.is_some() {
            super::State { records: super::RecordSet::default(), partial_records: true, ..(*base).clone() }
        }
        else {
            super::State {
                records: super::RecordSet::layered(base.records.base_arc(), base.records.overlay_owned()),
                ..(*base).clone()
            }
        };
        let base_sequence = lease::read_u64_meta(&base.records, lease::META_COMMIT_SEQ);
        Ok(WriteTxn {
            conn,
            buf: TxnBuffer {
                base,
                pages,
                loaded_objects: BTreeSet::new(),
                state,
                journal: TxnJournal::default(),
                savepoints: Vec::new(),
                base_sequence,
                snapshot_now,
                metadata_dirty: false,
            },
            finished: false,
        })
    }

    /// Pin a committed read view.
    ///
    /// The view carries the commit sequence it was taken at, so a host can
    /// order cached results and reject late stale responses. Multiple queries
    /// and pages run through the same view handle, and later publishes stay
    /// invisible to it.
    ///
    /// A memory-backed view pins the committed mirror image. A file-backed
    /// view pins a storage page-view generation instead : opening it
    /// costs the generation handle plus the reserved metadata window of that
    /// generation — never a materialization of the whole image — and every
    /// later read through the handle resolves pages at the pinned generation,
    /// across commits and across checkpoints that overwrite the main file.
    pub fn read_view(&self) -> Result<ReadView> {
        self.guard_session_alive()?;
        let conn = self.session();
        // Pin the visibility instant **before** pinning the image, so the
        // clock and the image are same-generation : every record the
        // pinned image holds that was alive at the pinned instant stays alive
        // inside the view forever, and a commit that slips in between the two
        // reads carries deadlines computed from a later clock value, so it can
        // only add visible content, never falsely expire it. Reading the clock
        // after the image would let a concurrent tick expire a record that was
        // live when the view opened.
        let now = conn.now();
        // A frozen handle's resident image was realigned to a prefix whose
        // outcome is not yet confirmed : while frozen the pin reports
        // `None` under the storage lock, and the last confirmed mirror is the
        // read authority, so a new view never exposes a replayed unconfirmed
        // frame.
        if let Backend::File { .. } = conn.backend.as_ref() {
            if let Some((view, metadata, sequence)) = conn.open_pinned_view()? {
                // Long-read observability  and the snapshot-union
                // reference closure (storage wrap-up): the registry
                // entry carries the same page handle this view reads through,
                // so compaction keeps every blob the pinned generation can
                // still resolve.
                conn.register_read_view_pages(sequence, std::sync::Arc::clone(&metadata), std::sync::Arc::clone(&view));
                return Ok(ReadView { conn, sequence, source: super::ViewSource::Pages { view, metadata }, now });
            }
        }
        // Memory backend — and a frozen file handle — pin the committed mirror.
        let image = conn.current_image()?;
        let sequence = lease::read_u64_meta(&image.records, lease::META_COMMIT_SEQ);
        conn.register_read_view(sequence, std::sync::Arc::clone(&image));
        Ok(ReadView { conn, sequence, source: super::ViewSource::Mirror(image), now })
    }

    /// Record a narrowed publish in the conflict index.
    pub(crate) fn note_publish(&self, keys: impl IntoIterator<Item = String>, sequence: CommitSequence) {
        let mut changes = self.change_index.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        changes.record(keys, sequence);
    }

    /// Record a whole-image publish: no range stays provably unchanged.
    pub(crate) fn note_publish_wholesale(&self, sequence: CommitSequence) {
        let mut changes = self.change_index.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        changes.wholesale(sequence);
    }

    /// Record a catalog (DDL) publish scoped to the tables it moved: only a
    /// transaction whose journal touches one of them depends on it .
    pub(crate) fn note_publish_catalog(&self, tables: &BTreeSet<String>, sequence: CommitSequence) {
        if tables.is_empty() {
            return;
        }
        let mut changes = self.change_index.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        changes.record_catalog(tables.iter().cloned(), sequence);
    }
}

impl WriteTxn {
    /// The commit sequence this transaction was based on.
    pub fn base_sequence(&self) -> CommitSequence {
        self.buf.base_sequence
    }

    /// Whether the transaction has accumulated no private change yet.
    pub fn is_empty(&self) -> bool {
        self.buf.journal.keys.is_empty() && !self.buf.journal.wholesale
    }

    /// Create a named savepoint inside this transaction.
    ///
    /// The snapshot is the staged overlay plus the metadata fields: the overlay
    /// holds only the keys this transaction has touched, so taking a savepoint
    /// copies no record map.
    pub fn savepoint(&mut self, name: &str) -> Result<()> {
        if self.buf.savepoints.iter().any(|(existing, _)| existing == name) {
            return Err(Error::Schema { message: format!("savepoint `{name}` already exists") });
        }
        let state = &self.buf.state;
        let snapshot = super::Savepoint {
            overlay: state.records.overlay_owned(),
            schema: state.schema.clone(),
            identity_history: state.identity_history.clone(),
            resolved_contract: state.resolved_contract.clone(),
            unique_constraints: state.unique_constraints.clone(),
            layout_history: state.layout_history.clone(),
        };
        self.buf.savepoints.push((name.to_owned(), snapshot));
        Ok(())
    }

    /// Roll the transaction back to a named savepoint.
    ///
    /// Restoring rewrites the overlay and the metadata fields in place, so the
    /// transaction keeps its delta journal: the undone writes stay named in the
    /// journal with their original pre-images, and the observed keys and ranges
    /// stay recorded because undoing a write never undoes the fact that the
    /// transaction read what it read . No whole-image fence results.
    pub fn rollback_to_savepoint(&mut self, name: &str) -> Result<()> {
        let index = self
            .buf
            .savepoints
            .iter()
            .rposition(|(existing, _)| existing == name)
            .ok_or_else(|| Error::Schema { message: format!("savepoint `{name}` does not exist") })?;
        let (_, snapshot) = self.buf.savepoints.remove(index);
        // Drop every savepoint strictly above the named one so a later
        // rollback-to cannot jump past its own restore barrier.
        self.buf.savepoints.truncate(index);
        let state = &mut self.buf.state;
        state.records.set_overlay(snapshot.overlay);
        // A restore that lands the typed metadata on a different contract than
        // the transaction's base means the buffer has staged a metadata change
        // of its own: its publish must then carry its metadata, not the root's.
        let same_contract = match (&snapshot.resolved_contract, &self.buf.base.resolved_contract) {
            (Some(a), Some(b)) => std::sync::Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same_contract || snapshot.schema != self.buf.base.schema || snapshot.unique_constraints != self.buf.base.unique_constraints {
            self.buf.metadata_dirty = true;
        }
        state.schema = snapshot.schema;
        state.identity_history = snapshot.identity_history;
        state.resolved_contract = snapshot.resolved_contract;
        state.unique_constraints = snapshot.unique_constraints;
        state.layout_history = snapshot.layout_history;
        Ok(())
    }

    /// Release a named savepoint without rolling anything back.
    pub fn release_savepoint(&mut self, name: &str) -> Result<()> {
        let index = self
            .buf
            .savepoints
            .iter()
            .rposition(|(existing, _)| existing == name)
            .ok_or_else(|| Error::Schema { message: format!("savepoint `{name}` does not exist") })?;
        self.buf.savepoints.remove(index);
        Ok(())
    }

    /// Commit this transaction through the group-commit coordinator.
    ///
    /// The handle's buffer is handed to the coordinator, which runs the
    /// collect → validate → barrier → publish pipeline : this thread
    /// leads the group when the coordinator is idle, otherwise it joins the
    /// current group and waits for its receipt. Validation runs on the latest
    /// durable root plus the group's earlier candidates: every written key
    /// must still hold the value the transaction first saw, every observed
    /// point read must still return that value, and no recorded range may
    /// contain a change (indexed or from an earlier group member) newer than
    /// the base. A wholesale transaction is fenced by the commit sequence
    /// itself. On success the merged group publishes atomically after its
    /// durability barrier and the new commit sequence is returned; on conflict
    /// nothing publishes and the error is [`Error::TransactionConflict`]; a
    /// barrier whose durability outcome is unknown reports
    /// [`Error::CommitUnconfirmed`] for the whole group and freezes the handle
    /// . Either way the handle is consumed.
    pub fn commit(mut self) -> Result<CommitSequence> {
        let base_sequence = self.buf.base_sequence;
        let buf = self.take_buffer();
        let outcome = self.conn.group_commit.submit(&self.conn, buf);
        // The receipt has arrived: the base is no longer a live snapshot,
        // whether the group published, rejected, or never accepted the member.
        self.conn.release_txn_base(base_sequence);
        outcome
    }

    /// Move the private buffer out to the coordinator and mark the handle
    /// consumed, so the drop path never double-releases the active count.
    fn take_buffer(&mut self) -> TxnBuffer {
        self.finished = true;
        std::mem::replace(&mut self.buf, TxnBuffer::empty())
    }

    /// Roll the transaction back, discarding every private change.
    ///
    /// The shared unique-key cache is untouched: a transaction statement runs
    /// with `index = None`, so nothing this handle staged ever entered it, and
    /// an unpublished buffer cannot corrupt a cache it never wrote.
    pub fn rollback(mut self) {
        self.finish_ok();
    }

    /// Access the shared connection internals for the delegating surface.
    pub(crate) fn conn_handle(&self) -> &Connection {
        &self.conn
    }

    /// Access the private buffer for statement routing.
    pub(crate) fn buffer_mut(&mut self) -> &mut TxnBuffer {
        &mut self.buf
    }

    /// Access the private buffer for reads inside the transaction.
    pub(crate) fn buffer(&self) -> &TxnBuffer {
        &self.buf
    }

    fn finish_ok(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        self.conn.release_txn_base(self.buf.base_sequence);
        self.conn.active_txns.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        if self.conn.active_txns.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            // No live transaction can consult the index anymore: every entry
            // describes a change at or below any future base, so drop them.
            let mut changes = self.conn.change_index.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            changes.last.clear();
            changes.catalog.clear();
        }
    }
}

/// A released read view stops pinning its image and leaves the long-read
/// accounting .
impl Drop for ReadView {
    fn drop(&mut self) {
        self.conn.unregister_read_view(self.sequence);
    }
}

/// A dropped, unconsumed `WriteTxn` discards its private state.
///
/// The coordinator never sees the changes and the active-transaction count is
/// released so the change index can prune. The unique-key cache needs nothing:
/// a transaction never maintained it .
impl Drop for WriteTxn {
    fn drop(&mut self) {
        if !self.finished {
            self.conn.release_txn_base(self.buf.base_sequence);
            self.conn.active_txns.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

impl ReadView {
    /// The commit sequence this view is pinned to.
    pub fn sequence(&self) -> CommitSequence {
        self.sequence
    }

    /// long-read budget: a view that fell more than the configured
    /// distance behind the head is terminated, not silently re-pinned. The
    /// access returns an explicit error; the pin releases when the handle
    /// drops, so version retention stays bounded by live, in-budget readers.
    fn guard_live(&self) -> Result<()> {
        if self.conn.read_view_expired(self.sequence) {
            return Err(Error::Busy { path: self.conn.busy_path(), mode: "read-view-budget" });
        }
        Ok(())
    }

    /// The state carrying this view's schema basis.
    ///
    /// A mirrored view reads it from the pinned image; a page-backed view
    /// decoded it from the pinned generation's reserved metadata at open.
    fn basis(&self) -> &State {
        match &self.source {
            ViewSource::Mirror(image) => image,
            ViewSource::Pages { metadata, .. } => metadata,
        }
    }

    /// Resolved schema contract pinned to this view's generation.
    pub fn basis_contract(&self) -> Option<Arc<schema_types::ResolvedContract>> {
        self.basis().resolved_contract.clone()
    }

    /// Execute a prepared read with positional values already in slot order.
    pub fn query_prepared_ordered(&self, stmt: &PreparedStatement, values: &[Value]) -> Result<Vec<QueryRow>> {
        let values = database_query::local::bind_ordered(stmt, values)?;
        self.run_prepared(stmt, &values)
    }

    /// Run a prepared read through whichever surface this view pins.
    fn run_prepared(&self, stmt: &PreparedStatement, values: &[Value]) -> Result<Vec<QueryRow>> {
        match &self.source {
            ViewSource::Mirror(image) => self.conn.run_prepared_read_view(image, stmt, values, self.now),
            ViewSource::Pages { view, metadata } => self.conn.run_prepared_read_view_pages(view, metadata, stmt, values, self.now),
        }
    }

    /// Execute a VOS read through this view.
    ///
    /// The statement is prepared and run against the generation pinned at
    /// view open, so a commit that lands in between is invisible to this
    /// query. A file-backed view materializes only the record window the plan
    /// can reach, through the pinned page handle .
    pub fn query_vos_with_params(&self, source: &str, named: &BTreeMap<String, Value>) -> Result<Vec<QueryRow>> {
        self.guard_live()?;
        let stmt = self.conn.prepare_vos_view(self.basis(), source)?;
        let values = database_query::local::bind_named(&stmt, named)?;
        self.run_prepared(&stmt, &values)
    }

    /// Execute a prepared read through this view.
    pub fn query_prepared(&self, stmt: &PreparedStatement, named: &BTreeMap<String, Value>) -> Result<Vec<QueryRow>> {
        self.guard_live()?;
        let values = database_query::local::bind_named(stmt, named)?;
        self.run_prepared(stmt, &values)
    }

    /// Prepare a VOS statement against this view's schema basis.
    pub fn prepare_vos(&self, source: &str) -> Result<PreparedStatement> {
        self.guard_live()?;
        self.conn.prepare_vos_view(self.basis(), source)
    }

    /// Fetch a raw byte record through this view.
    ///
    /// The expiry verdict uses the view's pinned instant, not the wall clock:
    /// the same key answers identically for the view's whole life .
    /// A page-backed view resolves the key through its pinned generation,
    /// reassembling a spilled value from that generation's chunk rows .
    pub fn get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        self.guard_live()?;
        match &self.source {
            ViewSource::Mirror(image) => {
                if ttl::is_expired(&image.records, key, self.now) {
                    return Ok(None);
                }
                Ok(image.records.get(key).cloned())
            }
            ViewSource::Pages { view, .. } => self.conn.view_read_record(view, key, self.now),
        }
    }

    /// Scan records through this view.
    ///
    /// Expiry is judged at the view's pinned instant — the same deadline-row
    /// authority [`Self::get`] consults, so the view's scan and point reads
    /// agree for the view's whole life . A page-backed view walks the
    /// pinned generation's leaves, bounded by the prefix window and the page
    /// limit, never the whole image .
    pub fn scan_prefix(&self, prefix: &str, after: Option<&str>, limit: usize) -> Result<Vec<(String, Vec<u8>)>> {
        self.guard_live()?;
        if limit == 0 {
            return Ok(Vec::new());
        }
        match &self.source {
            ViewSource::Mirror(image) => {
                let whole_table = prefix.is_empty();
                Ok(image
                    .records
                    .range(prefix, None)
                    .take_while(|(key, _)| key.starts_with(prefix))
                    .filter(|(key, _)| after.is_none_or(|cursor| key.as_str() > cursor))
                    .filter(|(key, _)| !(whole_table && ttl::is_reserved_key(key)))
                    .filter(|(key, _)| !ttl::is_expired(&image.records, key, self.now))
                    .take(limit)
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect())
            }
            ViewSource::Pages { view, .. } => self.conn.view_scan_page(view, prefix, after, limit, self.now),
        }
    }

    /// Access the underlying connection for the read surface.
    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }
}

/// Statement surface of the transaction handle.
///
/// Every method routes through the same engine paths the connection uses,
/// with the private buffer passed explicitly instead of consulted from a
/// connection slot.
impl WriteTxn {
    /// Prepare a VOS read against this transaction's schema basis.
    pub fn prepare_vos(&self, source: &str) -> Result<PreparedStatement> {
        self.conn.prepare_vos_txn(&self.buf, source)
    }

    /// Execute a VOS read inside the transaction.
    pub fn query_vos_with_params(&mut self, source: &str, named: &BTreeMap<String, Value>) -> Result<Vec<QueryRow>> {
        let stmt = self.conn.prepare_vos_txn(&self.buf, source)?;
        let values = database_query::local::bind_named(&stmt, named)?;
        self.conn.run_prepared_read_txn(&mut self.buf, &stmt, &values, None)
    }

    /// Execute a prepared read inside the transaction.
    pub fn query_prepared(&mut self, stmt: &PreparedStatement, named: &BTreeMap<String, Value>) -> Result<Vec<QueryRow>> {
        let values = database_query::local::bind_named(stmt, named)?;
        self.conn.run_prepared_read_txn(&mut self.buf, stmt, &values, None)
    }

    /// Execute a prepared read with positional values already in slot order.
    pub fn query_prepared_ordered(&mut self, stmt: &PreparedStatement, values: &[Value]) -> Result<Vec<QueryRow>> {
        let values = database_query::local::bind_ordered(stmt, values)?;
        self.conn.run_prepared_read_txn(&mut self.buf, stmt, &values, None)
    }

    /// Resolved schema contract pinned to this transaction's basis.
    pub fn basis_contract(&self) -> Option<std::sync::Arc<schema_types::ResolvedContract>> {
        self.buf.state.resolved_contract.clone()
    }

    /// Execute a VOS write program inside the transaction.
    pub fn execute_vos_write_with_params(&mut self, source: &str, named: &BTreeMap<String, Value>) -> Result<()> {
        self.conn.execute_vos_write_txn(&mut self.buf, source, named)?;
        Ok(())
    }

    /// Execute a prepared plan (read or write) inside the transaction.
    pub fn execute_plan(&mut self, stmt: &PreparedStatement, values: &[Value]) -> Result<super::PlanOutcome> {
        self.conn.execute_plan_txn(&mut self.buf, stmt, values)
    }

    /// Insert or replace a raw record inside the transaction.
    pub fn put(&mut self, key: impl Into<String>, value: impl AsRef<[u8]>) -> Result<()> {
        let key = key.into();
        self.conn.load_txn_keys(&mut self.buf, [key.clone()], false)?;
        journal_touch(&mut self.buf, &key);
        self.buf.state.records.insert(key, value.as_ref().to_vec());
        Ok(())
    }

    /// Remove a raw record inside the transaction.
    pub fn delete(&mut self, key: impl AsRef<str>) -> Result<bool> {
        let key = key.as_ref().to_owned();
        self.conn.load_txn_keys(&mut self.buf, [key.clone()], false)?;
        journal_touch(&mut self.buf, &key);
        Ok(self.buf.state.records.remove(&key).is_some())
    }

    /// Fetch a raw record through the transaction buffer.
    ///
    /// The expiry verdict uses the transaction's pinned instant, matching the
    /// pre-image the journal records and the validation the coordinator runs:
    /// expiry is symmetric for reads and staged writes inside one snapshot
    /// .
    pub fn get(&mut self, key: &str) -> Result<Option<Vec<u8>>> {
        self.conn.load_txn_keys(&mut self.buf, [key.to_owned()], true)?;
        self.buf.journal.observed.insert(key.to_owned());
        if crate::engine::kv::retention::is_expired(&self.buf.state.records, key, self.buf.snapshot_now) {
            return Ok(None);
        }
        Ok(self.buf.state.records.get(key).cloned())
    }

    /// Scan records in lexical order inside the transaction.
    ///
    /// Expiry is judged at the transaction's pinned instant — the same
    /// deadline-row authority [`Self::get`] and the journal's pre-images use,
    /// so visibility stays symmetric inside one snapshot .
    pub fn scan_prefix(&mut self, prefix: &str, after: Option<&str>, limit: usize) -> Result<Vec<(String, Vec<u8>)>> {
        let window = database_query::local::ReadWindow { start: prefix.to_owned(), end: Connection::prefix_upper_bound(prefix) };
        self.buf.journal.record_range(&window);
        self.conn.load_txn_window(&mut self.buf, Some(&window), true)?;
        let whole_table = prefix.is_empty();
        Ok(self
            .buf
            .state
            .records
            .range(prefix, None)
            .take_while(|(key, _)| key.starts_with(prefix))
            .filter(|(key, _)| after.is_none_or(|cursor| key.as_str() > cursor))
            .filter(|(key, _)| !(whole_table && crate::engine::kv::retention::is_reserved_key(key)))
            .filter(|(key, _)| !ttl::is_expired(&self.buf.state.records, key, self.buf.snapshot_now))
            .take(limit)
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect())
    }

    /// Commit a batch of record changes inside the transaction.
    pub fn write_batch(&mut self, changes: &[(String, Option<Vec<u8>>)]) -> Result<()> {
        self.conn.load_txn_keys(&mut self.buf, changes.iter().map(|(key, _)| key.clone()), false)?;
        for (key, value) in changes {
            journal_touch(&mut self.buf, key);
            match value {
                Some(bytes) => {
                    self.buf.state.records.insert(key.clone(), bytes.clone());
                }
                None => {
                    self.buf.state.records.remove(key);
                }
            }
        }
        Ok(())
    }

    /// Replace or delete a key only if the buffer holds `expected`.
    pub fn compare_exchange(&mut self, key: &str, expected: Option<&[u8]>, replacement: Option<&[u8]>) -> Result<bool> {
        self.conn.load_txn_keys(&mut self.buf, [key.to_owned()], true)?;
        journal_touch(&mut self.buf, key);
        if self.buf.state.records.get(key).map(Vec::as_slice) != expected {
            return Ok(false);
        }
        match replacement {
            Some(bytes) => {
                self.buf.state.records.insert(key.to_owned(), bytes.to_vec());
            }
            None => {
                self.buf.state.records.remove(key);
            }
        }
        Ok(true)
    }
}

/// Register a key as written, keeping the first durable pre-image.
///
/// A key missing from `prior` was absent from the image when the transaction
/// first wrote it, exactly like the narrowed statement path records it.
///
/// A record that is expired at the transaction's pinned instant is logically
/// absent, so it records no pre-image: the write overwrites an invisible row,
/// and validation compares against `None` — the same verdict the read path
/// gave inside the snapshot (, expiry symmetry).
fn journal_touch(buf: &mut TxnBuffer, key: &str) {
    if buf.journal.keys.insert(key.to_owned()) {
        if crate::engine::kv::retention::is_expired(&buf.state.records, key, buf.snapshot_now) {
            return;
        }
        if let Some(value) = buf.state.records.get(key) {
            buf.journal.prior.insert(key.to_owned(), value.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::connection::{Connection, RecordSet};

    const SCHEMA: &str = "table Counter { @@id: i64, name: utf8, v: i64 }";
    const SCHEMA_WIDE: &str = "table Counter { @@id: i64, name: utf8, v: i64, memo: utf8? }";

    #[test]
    fn begin_and_commit_never_copy_the_record_map() {
        let conn = Connection::open_in_memory().unwrap();
        conn.ensure_schema(SCHEMA).unwrap();
        for index in 0..1000u32 {
            conn.put(format!("row/Counter/{index:04}"), vec![index as u8; 8]).unwrap();
        }
        let before = conn.pinned_image().expect("mirror after seeded writes");
        let base = before.records.base_arc();
        assert!(before.records.as_whole().is_some(), "whole-image publishes install a compact mirror");

        let mut txn = conn.begin_write().unwrap();
        txn.put("row/Counter/0500", b"changed").unwrap();
        txn.commit().unwrap();

        let after = conn.pinned_image().expect("mirror after the transaction commit");
        let RecordSet::Layered { base: new_base, delta } = &after.records else {
            panic!("a single-key transaction commit must keep the shared base map");
        };
        assert!(std::sync::Arc::ptr_eq(new_base, &base), "the commit reuses the base map instead of copying it");
        // The overlay names exactly the touched key plus the commit sequence row.
        assert_eq!(delta.len(), 2, "the overlay stays proportional to the change set: {delta:?}");
        assert!(delta.contains_key("row/Counter/0500"));
        assert!(delta.contains_key(lease::META_COMMIT_SEQ));
        assert_eq!(after.records.get("row/Counter/0500").map(Vec::as_slice), Some(&b"changed"[..]));
    }

    #[test]
    fn overlay_compacts_once_it_reaches_half_the_base() {
        let base: BTreeMap<String, Vec<u8>> = (0..10u32).map(|index| (format!("k{index}"), vec![index as u8])).collect();
        let set = RecordSet::from_map(base);
        let narrow: BTreeMap<String, Option<Vec<u8>>> = (0..4u32).map(|index| (format!("k{index}"), Some(vec![0xF0u8]))).collect();
        let published = set.published(narrow);
        assert!(published.overlay().is_some_and(|delta| delta.len() == 4), "a narrow overlay stays layered");
        let wide: BTreeMap<String, Option<Vec<u8>>> = (0..5u32).map(|index| (format!("k{index}"), Some(vec![0xF0u8]))).collect();
        let published = set.published(wide);
        assert!(published.as_whole().is_some(), "an overlay reaching half the base folds back into a whole image");
        assert_eq!(published.len(), 10);
    }

    /// : a DDL publish fences only the tables it moved. An open delta
    /// transaction that touches none of them commits in parallel, and its
    /// delta carries the current root metadata, so the catalog survives it.
    #[test]
    fn an_unrelated_ddl_publish_commits_in_parallel_with_a_delta_transaction() {
        let conn = Connection::open_in_memory().unwrap();
        conn.ensure_schema("table A { @@id: i64, v: i64 } table B { @@id: i64, v: i64 }").unwrap();
        conn.execute_vos_write(r#"B.insert({ id: 1, v: 10 })"#).unwrap();

        // The transaction stages a row of B only.
        let mut txn = conn.begin_write().unwrap();
        txn.execute_vos_write_with_params(r#"B.insert({ id: 2, v: 20 })"#, &BTreeMap::new()).unwrap();

        // A deferred DDL adds a column to A: only A's stored shape moved.
        conn.migrate_schema_with_mode(
            "table A { @@id: i64, v: i64, w: i64 } table B { @@id: i64, v: i64 }",
            &crate::engine::catalog::RenameMap::default(),
            crate::engine::connection::MigrationMode::Deferred,
        )
        .unwrap();

        txn.commit().expect("an unrelated DDL must not fence a delta transaction on another table");

        // One commit authority: the delta publish carried the new catalog, so
        // the DDL is still durable after the transaction committed on top.
        assert_eq!(conn.schema_version().unwrap(), Some(2), "the delta publish must not rewind the catalog");
        let rows = conn.query_vos("B.all().collect()").unwrap();
        assert_eq!(rows.len(), 2, "both B rows published: {rows:?}");
    }

    /// : a DDL that moves the table an open transaction depends on
    /// conflicts with it — the transaction's staged bytes decode under the
    /// old layout, so publishing them after the catalog move is unsound.
    #[test]
    fn a_related_ddl_publish_conflicts_with_an_open_delta_transaction() {
        let conn = Connection::open_in_memory().unwrap();
        conn.ensure_schema("table A { @@id: i64, v: i64 } table B { @@id: i64, v: i64 }").unwrap();
        conn.execute_vos_write(r#"A.insert({ id: 1, v: 10 })"#).unwrap();

        let mut txn = conn.begin_write().unwrap();
        txn.execute_vos_write_with_params(r#"A.insert({ id: 2, v: 20 })"#, &BTreeMap::new()).unwrap();

        conn.migrate_schema_with_mode(
            "table A { @@id: i64, v: i64, w: i64 } table B { @@id: i64, v: i64 }",
            &crate::engine::catalog::RenameMap::default(),
            crate::engine::connection::MigrationMode::Deferred,
        )
        .unwrap();

        let error = txn.commit().err().expect("a DDL on the touched table must conflict");
        assert!(matches!(error, Error::TransactionConflict { .. }), "got {error:?}");
    }

    #[test]
    fn a_cold_file_transaction_materializes_only_the_keys_it_touches() {
        let dir = std::env::temp_dir().join(format!("yydb-cold-txn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cold.yydx");
        let conn = Connection::open_yydx(&path).unwrap();
        let mut seed = State::default();
        for index in 0..5_000u32 {
            seed.records.insert(format!("payload/{index:05}"), vec![index as u8; 32]);
        }
        conn.write_state(&seed).unwrap();
        drop(conn);

        let conn = Connection::open_yydx(&path).unwrap();
        assert!(!conn.is_mirror_warm(), "open must not materialize user rows");
        let mut txn = conn.begin_write().unwrap();
        assert!(txn.buf.pages.is_some(), "the transaction must pin the page generation");
        assert_eq!(txn.buf.state.records.iter().filter(|(key, _)| key.starts_with("payload/")).count(), 0);

        let key = "payload/02500";
        let before_reads = match conn.backend.as_ref() {
            Backend::File { database, .. } => database.lock().unwrap_or_else(|p| p.into_inner()).source_reads(),
            Backend::Memory { .. } => unreachable!(),
        };
        assert_eq!(txn.get(key).unwrap(), Some(vec![0xC4; 32]));
        txn.put(key, b"changed").unwrap();
        let after_reads = match conn.backend.as_ref() {
            Backend::File { database, .. } => database.lock().unwrap_or_else(|p| p.into_inner()).source_reads(),
            Backend::Memory { .. } => unreachable!(),
        };
        assert!(after_reads - before_reads <= 64, "a point read/write must not walk 5,000 rows: {before_reads} -> {after_reads}");
        assert_eq!(txn.buf.journal.keys, BTreeSet::from([key.to_owned()]));
        assert!(txn.buf.journal.prior.contains_key(key));
        assert!(txn.buf.journal.observed.contains(key));
        assert!(txn.buf.state.records.iter().filter(|(key, _)| key.starts_with("payload/")).count() <= 1);

        let metadata = conn.read_state_metadata().unwrap();
        let prepared = conn.prepare_transaction_delta(&txn.buf, &Arc::new(metadata)).unwrap();
        assert_eq!(prepared.delta.puts.len(), 1, "only the changed record is published");
        assert!(prepared.delta.deletes.is_empty());
        txn.commit().unwrap();
        assert!(!conn.is_mirror_warm(), "a cold commit must not install a partial root mirror");
        assert_eq!(conn.get(key).unwrap().as_deref(), Some(b"changed".as_slice()));
        drop(conn);

        let reopened = Connection::open_yydx(&path).unwrap();
        assert_eq!(reopened.get(key).unwrap().as_deref(), Some(b"changed".as_slice()));
        assert_eq!(reopened.get("payload/04999").unwrap(), Some(vec![0x87; 32]), "4999 as u8 is 135");
        drop(reopened);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn savepoint_rollback_keeps_the_delta_journal() {
        let conn = Connection::open_in_memory().unwrap();
        conn.ensure_schema(SCHEMA).unwrap();
        conn.put("row/Counter/1", vec![1u8; 8]).unwrap();
        conn.put("row/Counter/2", vec![2u8; 8]).unwrap();
        conn.put("row/Counter/3", vec![3u8; 8]).unwrap();

        let mut txn = conn.begin_write().unwrap();
        txn.put("row/Counter/1", vec![11u8; 8]).unwrap();
        txn.savepoint("keep").unwrap();
        txn.put("row/Counter/2", vec![22u8; 8]).unwrap();
        txn.rollback_to_savepoint("keep").unwrap();
        // The restore rewinds the overlay in place; the transaction stays a
        // delta transaction, so a disjoint writer can still commit.
        assert!(!txn.buffer().journal.wholesale, "a savepoint restore must not mark the transaction wholesale");

        let mut other = conn.begin_write().unwrap();
        other.put("row/Counter/3", vec![33u8; 8]).unwrap();
        other.commit().unwrap();

        txn.commit().unwrap();
        let image = conn.pinned_image().unwrap();
        assert_eq!(image.records.get("row/Counter/1").map(Vec::as_slice), Some(&[11u8; 8][..]));
        assert_eq!(image.records.get("row/Counter/2").map(Vec::as_slice), Some(&[2u8; 8][..]), "the undone write stays at its base value");
        assert_eq!(image.records.get("row/Counter/3").map(Vec::as_slice), Some(&[33u8; 8][..]));
    }
}
