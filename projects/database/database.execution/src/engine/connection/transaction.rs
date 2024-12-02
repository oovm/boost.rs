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
    kv::{lease, retention as ttl},
};
use database_query::local::{PreparedStatement, QueryRow};
use database_types::{CommitSequence, Value};

use super::{Connection, ReadView, State, TxnBuffer, TxnJournal, WriteTxn};

/// The value one committed image holds for `key`, with the same expiry filter
/// as [`Connection::read_record_unlocked`].
fn read_in_image<'a>(image: &'a State, key: &str) -> Option<&'a Vec<u8>> {
    if ttl::is_expired(&image.records, key) {
        return None;
    }
    image.records.get(key)
}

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
        // Pin the committed image and open an empty overlay on top of it: a
        // begin costs `Arc` clones of the base map and the staged change set,
        // never a copy of the record map itself (§17.3).
        let base = conn.current_image()?;
        let state = super::State {
            records: super::RecordSet::layered(base.records.base_arc(), base.records.overlay_owned()),
            ..(*base).clone()
        };
        let base_sequence = lease::read_u64_meta(&base.records, lease::META_COMMIT_SEQ);
        conn.active_txns.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(WriteTxn {
            conn,
            buf: TxnBuffer {
                base,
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
    /// and pages run through the same view handle. The whole committed image
    /// is pinned at open: later publishes install newer mirrors and stay
    /// invisible to this view.
    pub fn read_view(&self) -> Result<ReadView> {
        self.guard_session_alive()?;
        let conn = self.session();
        let image = conn.current_image()?;
        let sequence = lease::read_u64_meta(&image.records, lease::META_COMMIT_SEQ);
        Ok(ReadView { conn, sequence, image })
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
    /// transaction read what it read (§17.4). No whole-image fence results.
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
        // Validation runs against the current committed image, not the durable
        // storage: the mirror is installed by every publish under this same
        // lock, so it is the latest image, and per-key checks are map lookups
        // instead of record-tree reads.
        let current_image = self.conn.current_image()?;
        let current = lease::read_u64_meta(&current_image.records, lease::META_COMMIT_SEQ);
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
                // A wholesale publish rewrote the metadata the delta publish
                // carries along, so it fences every delta transaction even
                // before the range walk.
                let hit = changes.wholesale_upto > base
                    || self.buf.journal.ranges.iter().any(|(start, end)| changes.range_changed(start, end.as_deref(), base));
                if hit {
                    drop(changes);
                    self.finish_failed();
                    return conflict(self.buf.base_sequence, current);
                }
            }
            for key in &self.buf.journal.keys {
                let expected = self.buf.journal.prior.get(key).map(Vec::as_slice);
                let found = read_in_image(&current_image, key).map(Vec::as_slice);
                if found != expected {
                    self.finish_failed();
                    return conflict(self.buf.base_sequence, current);
                }
            }
            for key in &self.buf.journal.observed {
                if self.buf.journal.keys.contains(key) {
                    continue;
                }
                let expected = read_in_image(&self.buf.base, key).map(Vec::as_slice);
                let found = read_in_image(&current_image, key).map(Vec::as_slice);
                if found != expected {
                    self.finish_failed();
                    return conflict(self.buf.base_sequence, current);
                }
            }
        }
        // Validation passed: publish the transaction and record its changes.
        // Only a transaction whose change set cannot be named by keys (a
        // metadata or DDL change, an unprovable operator) falls back to the
        // whole-image publish; record-level writes always take the delta.
        let sequence = if self.buf.journal.wholesale {
            self.conn.write_state(&self.buf.state)?
        }
        else {
            self.conn.write_transaction_delta(&self.buf, &current_image)?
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
    ///
    /// The statement is prepared and run against the image pinned at view
    /// open, so a commit that lands in between is invisible to this query.
    pub fn query_vos_with_params(&self, source: &str, named: &BTreeMap<String, Value>) -> Result<Vec<QueryRow>> {
        let stmt = self.conn.prepare_vos_view(&self.image, source)?;
        let values = database_query::local::bind_named(&stmt, named)?;
        self.conn.run_prepared_read_view(&self.image, &stmt, &values)
    }

    /// Execute a prepared read through this view.
    pub fn query_prepared(&self, stmt: &PreparedStatement, named: &BTreeMap<String, Value>) -> Result<Vec<QueryRow>> {
        let values = database_query::local::bind_named(stmt, named)?;
        self.conn.run_prepared_read_view(&self.image, stmt, &values)
    }

    /// Prepare a VOS statement against this view's schema basis.
    pub fn prepare_vos(&self, source: &str) -> Result<PreparedStatement> {
        self.conn.prepare_vos_view(&self.image, source)
    }

    /// Fetch a raw byte record through this view.
    pub fn get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        if crate::engine::kv::retention::is_expired(&self.image.records, key) {
            return Ok(None);
        }
        Ok(self.image.records.get(key).cloned())
    }

    /// Scan records through this view.
    pub fn scan_prefix(&self, prefix: &str, after: Option<&str>, limit: usize) -> Result<Vec<(String, Vec<u8>)>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let whole_table = prefix.is_empty();
        Ok(self
            .image
            .records
            .range(prefix, None)
            .take_while(|(key, _)| key.starts_with(prefix))
            .filter(|(key, _)| after.is_none_or(|cursor| key.as_str() > cursor))
            .filter(|(key, _)| !(whole_table && crate::engine::kv::retention::is_reserved_key(key)))
            .take(limit)
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect())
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
            .range(prefix, None)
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

    #[test]
    fn wholesale_metadata_publish_fences_open_delta_transactions() {
        let conn = Connection::open_in_memory().unwrap();
        conn.ensure_schema(SCHEMA).unwrap();
        conn.put("row/Counter/1", vec![1u8; 8]).unwrap();
        conn.put("row/Counter/2", vec![2u8; 8]).unwrap();

        // Transaction A only touches key 1.
        let mut txn = conn.begin_write().unwrap();
        txn.put("row/Counter/1", vec![9u8; 8]).unwrap();

        // A DDL publish rewrites metadata wholesale: even a disjoint-key delta
        // transaction must be fenced, because its delta publish carries the old
        // metadata image along.
        conn.migrate_schema(SCHEMA_WIDE, &crate::engine::catalog::RenameMap::default()).unwrap();

        let error = txn.commit().err().expect("a wholesale metadata publish must fence an open delta transaction");
        assert!(matches!(error, Error::TransactionConflict { .. }), "got {error:?}");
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
