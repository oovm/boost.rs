//! Handle-owned transactions and pinned read views (§17.2).
//!
//! There is no connection-level transaction slot and no cross-session
//! operation lock. [`Connection::begin_write`] returns a [`WriteTxn`] handle
//! that owns its private buffer; [`Connection::read_view`] returns a
//! [`ReadView`] bound to one committed version. `commit` and `rollback`
//! consume the handle, and dropping it without either recovers the private
//! state before the coordinator ever sees it.
//!
//! Commit runs on a single coordinator: one `commit_lock` orders validation
//! and publication, and the [`ChangeIndex`](super::ChangeIndex) records which
//! keys each publish changed. A transaction validates its write set by exact
//! value comparison, its observed point reads by value, and its observed
//! ranges against the index, so two transactions writing disjoint keys both
//! commit while same-key writers, delete-then-recreate and range phantoms are
//! rejected. A transaction whose dependencies cannot be named at all (an
//! unprovable operator, a savepoint restore) keeps the whole-image fence.

use std::collections::BTreeMap;

use crate::engine::{
    Error, Result,
    kv::lease,
};
use database_query::local::{PreparedStatement, QueryRow};
use database_types::{CommitSequence, Value};

use super::{Connection, ReadView, TxnBuffer, TxnJournal, WriteTxn};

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
        let state = conn.read_state()?;
        let base_sequence = lease::read_u64_meta(&state.records, lease::META_COMMIT_SEQ);
        conn.active_txns.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(WriteTxn {
            conn,
            buf: TxnBuffer {
                state,
                journal: TxnJournal::default(),
                savepoints: Vec::new(),
                base_sequence,
            },
            finished: false,
        })
    }

    /// Pin a committed read view.
    ///
    /// The view carries the commit sequence it was taken at, so a host can
    /// order cached results and reject late stale responses. Multiple queries
    /// and pages run through the same view handle.
    pub fn read_view(&self) -> Result<ReadView> {
        self.guard_session_alive()?;
        let conn = self.session();
        let metadata = conn.read_state_metadata()?;
        let sequence = lease::read_u64_meta(&metadata.records, lease::META_COMMIT_SEQ);
        Ok(ReadView { conn, sequence })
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
    pub fn savepoint(&mut self, name: &str) -> Result<()> {
        if self.buf.savepoints.iter().any(|(existing, _)| existing == name) {
            return Err(Error::Schema { message: format!("savepoint `{name}` already exists") });
        }
        self.buf.savepoints.push((name.to_owned(), self.buf.state.clone()));
        Ok(())
    }

    /// Roll the transaction back to a named savepoint.
    ///
    /// Restoring marks the transaction wholesale: the journal can no longer
    /// name which keys the undone writes had held, so the commit falls back to
    /// the whole-image sequence fence.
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
        self.buf.state = snapshot;
        self.buf.journal.wholesale = true;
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

    /// Commit this transaction through the coordinator.
    ///
    /// Validation runs on the latest durable root: every written key must
    /// still hold the value the transaction first saw, every observed point
    /// read must still return that value, and no recorded range may contain a
    /// change newer than the base. A wholesale transaction is fenced by the
    /// commit sequence itself. On success the delta publishes atomically and
    /// the new commit sequence is returned; on conflict nothing publishes and
    /// the error is [`Error::TransactionConflict`]. Either way the handle is
    /// consumed.
    pub fn commit(mut self) -> Result<CommitSequence> {
        // The coordinator owns commit ordering. The lock is taken through a
        // local `Arc` clone so validation may mutate `self` while the guard is
        // alive.
        let commit_lock = std::sync::Arc::clone(&self.conn.commit_lock);
        let _guard = commit_lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let durable = self.conn.read_state_metadata()?;
        let current = lease::read_u64_meta(&durable.records, lease::META_COMMIT_SEQ);
        let conflict = |expected, found| Err(Error::TransactionConflict { expected, found });
        if self.buf.journal.wholesale {
            if current != self.buf.base_sequence {
                self.finish_failed();
                return conflict(self.buf.base_sequence, current);
            }
        }
        else {
            {
                let change_index = std::sync::Arc::clone(&self.conn.change_index);
                let changes = change_index.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                let base = self.buf.base_sequence;
                let hit = self.buf.journal.ranges.iter().any(|(start, end)| changes.range_changed(start, end.as_deref(), base));
                if hit {
                    drop(changes);
                    self.finish_failed();
                    return conflict(self.buf.base_sequence, current);
                }
            }
            for key in &self.buf.journal.keys {
                let expected = self.buf.journal.prior.get(key).map(Vec::as_slice);
                let found = self.conn.read_record_unlocked(key)?;
                if found.as_deref() != expected {
                    self.finish_failed();
                    return conflict(self.buf.base_sequence, current);
                }
            }
            for key in &self.buf.journal.observed {
                if self.buf.journal.keys.contains(key) {
                    continue;
                }
                let expected = self.buf.state.records.get(key).map(Vec::as_slice);
                let found = self.conn.read_record_unlocked(key)?;
                if found.as_deref() != expected {
                    self.finish_failed();
                    return conflict(self.buf.base_sequence, current);
                }
            }
        }
        // Validation passed: publish the transaction and record its changes.
        // The journal delta path works on both images; only a transaction that
        // cannot name its change set falls back to the whole-image publish.
        let sequence = if self.buf.journal.wholesale || self.conn.publishes_everything() {
            let sequence = self.conn.write_state(&self.buf.state)?;
            self.conn.note_publish_wholesale(sequence);
            sequence
        }
        else {
            let keys: Vec<String> = self.buf.journal.keys.iter().cloned().collect();
            let journal = &self.buf.journal;
            let state = std::mem::take(&mut self.buf.state);
            let sequence = self.conn.write_transaction_delta(state, journal)?;
            self.conn.note_publish(keys, sequence);
            sequence
        };
        // The shared unique-key cache was never maintained for the private
        // writes, and the durable image moved underneath it.
        self.conn.unique_index.invalidate_all();
        self.finish_ok();
        Ok(sequence)
    }

    /// Roll the transaction back, discarding every private change.
    pub fn rollback(mut self) {
        self.conn_handle().unique_index.invalidate_all();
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

    fn finish_failed(&mut self) {
        // The transaction is over and nothing published; the unique-key index
        // may have been maintained against the discarded buffer.
        self.conn.unique_index.invalidate_all();
        self.finish_ok();
    }

    fn finish_ok(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        self.conn.active_txns.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        if self.conn.active_txns.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            // No live transaction can consult the index anymore: every entry
            // describes a change at or below any future base, so drop them.
            let mut changes = self.conn.change_index.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            changes.last.clear();
        }
    }
}

/// A dropped, unconsumed `WriteTxn` discards its private state.
///
/// The coordinator never sees the changes, the active-transaction count is
/// released so the change index can prune, and the shared unique-key cache is
/// invalidated because the buffer may have planned against it.
impl Drop for WriteTxn {
    fn drop(&mut self) {
        if !self.finished {
            self.conn_handle().unique_index.invalidate_all();
            self.conn.active_txns.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

impl ReadView {
    /// The commit sequence this view is pinned to.
    pub fn sequence(&self) -> CommitSequence {
        self.sequence
    }

    /// Execute a VOS read through this view.
    pub fn query_vos_with_params(&self, source: &str, named: &BTreeMap<String, Value>) -> Result<Vec<QueryRow>> {
        self.conn.query_vos_with_params(source, named)
    }

    /// Execute a prepared read through this view.
    pub fn query_prepared(&self, stmt: &PreparedStatement, named: &BTreeMap<String, Value>) -> Result<Vec<QueryRow>> {
        self.conn.query_prepared(stmt, named)
    }

    /// Prepare a VOS statement against this view's schema basis.
    pub fn prepare_vos(&self, source: &str) -> Result<PreparedStatement> {
        self.conn.prepare_vos(source)
    }

    /// Fetch a raw byte record through this view.
    pub fn get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        self.conn.get(key)
    }

    /// Scan records through this view.
    pub fn scan_prefix(&self, prefix: &str, after: Option<&str>, limit: usize) -> Result<Vec<(String, Vec<u8>)>> {
        self.conn.scan_prefix(prefix, after, limit)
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
        journal_touch(&mut self.buf, &key);
        self.buf.state.records.insert(key, value.as_ref().to_vec());
        Ok(())
    }

    /// Remove a raw record inside the transaction.
    pub fn delete(&mut self, key: impl AsRef<str>) -> Result<bool> {
        let key = key.as_ref().to_owned();
        journal_touch(&mut self.buf, &key);
        Ok(self.buf.state.records.remove(&key).is_some())
    }

    /// Fetch a raw record through the transaction buffer.
    pub fn get(&mut self, key: &str) -> Result<Option<Vec<u8>>> {
        self.buf.journal.observed.insert(key.to_owned());
        if crate::engine::kv::retention::is_expired(&self.buf.state.records, key) {
            return Ok(None);
        }
        Ok(self.buf.state.records.get(key).cloned())
    }

    /// Scan records in lexical order inside the transaction.
    pub fn scan_prefix(&mut self, prefix: &str, after: Option<&str>, limit: usize) -> Result<Vec<(String, Vec<u8>)>> {
        self.buf.journal.record_range(&database_query::local::ReadWindow {
            start: prefix.to_owned(),
            end: Connection::prefix_upper_bound(prefix),
        });
        let whole_table = prefix.is_empty();
        Ok(self
            .buf
            .state
            .records
            .range(prefix.to_owned()..)
            .take_while(|(key, _)| key.starts_with(prefix))
            .filter(|(key, _)| after.is_none_or(|cursor| key.as_str() > cursor))
            .filter(|(key, _)| !(whole_table && crate::engine::kv::retention::is_reserved_key(key)))
            .take(limit)
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect())
    }

    /// Commit a batch of record changes inside the transaction.
    pub fn write_batch(&mut self, changes: &[(String, Option<Vec<u8>>)]) -> Result<()> {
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
fn journal_touch(buf: &mut TxnBuffer, key: &str) {
    if buf.journal.keys.insert(key.to_owned()) {
        if let Some(value) = buf.state.records.get(key) {
            buf.journal.prior.insert(key.to_owned(), value.clone());
        }
    }
}
