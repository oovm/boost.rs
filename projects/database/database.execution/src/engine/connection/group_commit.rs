//! Group commit coordinator .
//!
//! Three responsibilities, three stages, one pipeline:
//!
//! - **Collection.** The first committer to reach an idle coordinator becomes
//!   the leader; later arrivals enqueue on the same coordinator and park on the
//!   condvar until their receipt. The queue is bounded: at most the
//!   connection's group cap (default `MAX_GROUP`) transactions ride one
//!   barrier, at most `MAX_QUEUE` committers wait. An
//!   over-cap arrival is rejected with [`Error::Busy`] instead of silently
//!   starting its own group, and a group that filled up simply leaves the rest
//!   for the next batch.
//! - **Validation.** The leader validates members serially in arrival order
//!   against "root plus the images the earlier members already applied", so a
//!   later member sees earlier candidates: a same-key writer behind an
//!   un-durable candidate conflicts here (lost update and write skew), and a
//!   conflicting member exits the group with [`Error::TransactionConflict`]
//!   without blocking the others.
//! - **Barrier and publish.** Every passing member goes through one
//!   `Database::commit_deltas` durability barrier. Receipts — conflicts
//!   included — are only handed out after the barrier resolves, which is the
//!   contract sentence "a conflict verdict that depends on an un-durable
//!   candidate is confirmed only when the sync succeeds": the verdict and the
//!   candidate it depended on become durable facts together. On success the
//!   merged image is installed into root once (publish after durable); before
//!   the barrier no member result is visible. On failure root stays untouched
//!   and the whole batch reports [`Error::CommitUnconfirmed`].
//!
//! A single-member group takes the exact same path as a multi-member one: the
//! pipeline has one shape, never a size-1 fork. A wholesale member (a
//! whole-image publish) flushes the delta segment collected before it and then
//! runs its own barrier segment inside the same pipeline, because its publish
//! primitive has always been the whole snapshot.

use std::{
    collections::{BTreeSet, VecDeque},
    sync::{Arc, Condvar, Mutex},
};

use crate::engine::{Error, Result, kv::lease};
use database_storage::local::DeltaCommit;

use super::{Backend, Connection, TxnBuffer};
use super::state::PreparedDelta;

/// Default maximum transactions one barrier publishes. Overridable per
/// connection via [`Connection::set_group_commit_limit`].
///
/// Measured 2026-11-29 (`tests/engine/bench_thresholds.rs`, release, 8 writer
/// threads × 250 commits, disjoint keys): throughput plateaus at ~1.55k
/// commits/s from cap 8 upward (cap 1 serializes barriers and reaches only
/// ~0.5k/s with 14ms p50); caps 32/64/256 sit within noise of the plateau,
/// and 64 recorded the best p99 (4.3ms). 64 keeps the plateau while bounding
/// one round's collect window, so it ships as the default.
pub(crate) const MAX_GROUP: usize = 64;
/// Maximum committers allowed to wait for a group; also the ceiling a host may
/// raise the per-round cap to.
pub(crate) const MAX_QUEUE: usize = 1024;

/// Shared group-commit state of one database.
#[derive(Default)]
pub(crate) struct CommitCoordinator {
    state: Mutex<CoordinatorState>,
}

#[derive(Default)]
struct CoordinatorState {
    leader_running: bool,
    queue: VecDeque<Arc<Slot>>,
}

/// One commit handed from its thread to the leader.
///
/// Each slot carries its own condvar paired with its own `outcome` lock: a
/// single shared condvar waited on by many distinct per-slot outcome mutexes
/// is undefined behavior (macOS `pthread` aborts with "condition variable with
/// two mutexes"; glibc silently tolerates it). Per-slot signalling also wakes
/// exactly the one follower whose receipt arrived, not the whole queue.
struct Slot {
    request: Mutex<Option<TxnBuffer>>,
    outcome: Mutex<Option<Result<u64>>>,
    cv: Condvar,
}

impl CommitCoordinator {
    /// Hand one prepared transaction to the coordinator and wait for its
    /// receipt. The leader runs the whole group pipeline (including its own
    /// member); followers park until the leader delivers.
    pub(crate) fn submit(&self, conn: &Connection, buf: TxnBuffer) -> Result<u64> {
        let slot = Arc::new(Slot { request: Mutex::new(Some(buf)), outcome: Mutex::new(None), cv: Condvar::new() });
        let is_leader = {
            let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.leader_running && state.queue.len() >= MAX_QUEUE {
                drop(state);
                // The transaction never joined a group: release its slot in
                // the active set and let the caller retry (backpressure).
                conn.finish_committed_txn();
                return Err(Error::Busy { path: conn.busy_path(), mode: "commit-queue" });
            }
            state.queue.push_back(Arc::clone(&slot));
            if state.leader_running {
                false
            }
            else {
                state.leader_running = true;
                true
            }
        };
        if is_leader {
            self.run_leader(conn);
        }
        else {
            let mut outcome = slot.outcome.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            while outcome.is_none() {
                outcome = slot.cv.wait(outcome).unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        }
        slot.outcome
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .expect("the leader delivers an outcome for every member of every batch it drains")
    }

    /// Drain the queue batch by batch until it empties, then release leadership.
    fn run_leader(&self, conn: &Connection) {
        loop {
            // Take one batch of at most MAX_GROUP members. Leadership itself is
            // held across rounds so late arrivals still join this coordinator
            // instead of self-grouping, but the database-wide publish lock is
            // taken per round: after each barrier the lock is released, so a
            // DDL or wholesale publish can interleave instead of starving
            // behind a continuous commit stream . The pipeline shape
            // is identical for one member and for a full group.
            let batch = {
                let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                if state.queue.is_empty() {
                    state.leader_running = false;
                    return;
                }
                // A group that filled up leaves the remainder for the next
                // round: over-cap arrivals go to a later group, never a
                // silent self-group.
                let take = state.queue.len().min(conn.group_commit_limit());
                state.queue.drain(..take).collect::<Vec<_>>()
            };
            let _guard = conn.commit_lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            conn.process_commit_batch(batch, self);
        }
    }

    /// Hand one member its receipt and wake its thread.
    fn deliver(&self, slot: &Arc<Slot>, outcome: Result<u64>) {
        *slot.outcome.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(outcome);
        slot.cv.notify_all();
    }
}

/// One member's result as the leader computed it, before the group's
/// durability barrier resolved.
///
/// A verdict that rested on an earlier member's not-yet-durable candidate is
/// only a *provisional* conflict: confirms it with the same barrier
/// that makes the candidate durable. If that barrier fails, the candidate never
/// became a committed fact, so the verdict turns into `CommitUnconfirmed`
/// instead of a conflict that never happened.
enum MemberExit {
    /// A wholesale member published under its own barrier segment.
    Committed(u64),
    /// A verdict that depends only on durable state.
    Confirmed(Error),
    /// A verdict that depends on a candidate this batch has not made durable.
    CandidateDependent(Error),
}

impl Connection {
    /// Run the collect-validate-barrier-publish pipeline over one batch.
    pub(crate) fn process_commit_batch(&self, batch: Vec<Arc<Slot>>, coordinator: &CommitCoordinator) {
        let members: Vec<(Arc<Slot>, TxnBuffer)> = batch
            .into_iter()
            .filter_map(|slot| {
                let buf = slot.request.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take();
                buf.map(|buf| (slot, buf))
            })
            .collect();
        let member_count = members.len();
        let cold_file = matches!(self.backend.as_ref(), Backend::File { .. }) && self.pinned_image().is_none();
        let current_result = if cold_file {
            self.read_state_metadata().map(|state| {
                let mut state = state;
                state.partial_records = true;
                Arc::new(state)
            })
        }
        else {
            self.current_image()
        };
        let mut current = match current_result {
            Ok(image) => image,
            Err(error) => {
                for (slot, _) in members {
                    coordinator.deliver(&slot, Err(error.clone_for_fanout()));
                }
                self.finish_committed_txns(member_count);
                return;
            }
        };
        let mut current_sequence = lease::read_u64_meta(&current.records, lease::META_COMMIT_SEQ);
        // Rules the group must re-enforce at publish time. A transaction checked
        // uniqueness against its private buffer at statement time; a sibling
        // that commits ahead of it inside this group was not in that buffer.
        // The progressive image — root plus every earlier member's applied
        // image — is the first view that contains both, so each member's staged
        // unique values are re-checked against it here .
        let merged = self.merged_constraints(&current);
        // Keys moved by earlier passing members of this group. They are not in
        // the conflict index until the barrier runs, so the batch-local set is
        // what makes "later members see earlier candidates" true for point keys
        // and ranges alike.
        let mut batch_changed: BTreeSet<String> = BTreeSet::new();
        let mut prepared: Vec<(Arc<Slot>, PreparedDelta)> = Vec::new();
        let mut exited: Vec<(Arc<Slot>, MemberExit)> = Vec::new();
        let mut wholesale_published = false;
        // Set once a barrier inside this batch failed: every member still owed
        // a receipt has an unknown outcome, because the committed prefix its
        // verdict would rest on is no longer known to be durable .
        let mut barrier_failed = false;
        for (slot, buf) in members {
            if barrier_failed {
                exited.push((slot, MemberExit::CandidateDependent(Error::CommitUnconfirmed { path: self.busy_path() })));
                continue;
            }
            // Validate against the versioned conflict domain: durable changes
            // come from the coordinator's index, earlier group candidates from
            // the batch-local set. Bytes never decide a conflict .
            if let Some(found) = self.validate_member(&buf, current_sequence, &batch_changed) {
                let conflict = Error::TransactionConflict { expected: buf.base_sequence, found };
                if prepared.is_empty() {
                    exited.push((slot, MemberExit::Confirmed(conflict)));
                }
                else {
                    exited.push((slot, MemberExit::CandidateDependent(conflict)));
                }
                continue;
            }
            if buf.journal.wholesale {
                // A whole-image publish is its own barrier segment; flush the
                // delta members collected ahead of it first, in order. The
                // member carries the next sequence of the group's progressive
                // view, never its own base .
                if !self.flush_delta_group(&mut prepared, coordinator) {
                    // The segment before the wholesale member did not become
                    // durable: neither this member's publish nor the receipts
                    // after it have a known prefix.
                    barrier_failed = true;
                    exited.push((slot, MemberExit::CandidateDependent(Error::CommitUnconfirmed { path: self.busy_path() })));
                    continue;
                }
                match self.write_state_at(&buf.state, current_sequence + 1) {
                    Ok(sequence) => {
                        current_sequence = sequence;
                        wholesale_published = true;
                        exited.push((slot, MemberExit::Committed(sequence)));
                    }
                    Err(error) => exited.push((slot, MemberExit::Confirmed(error.clone_for_fanout()))),
                }
                if let Some(image) = self.pinned_image() {
                    current = image;
                }
                continue;
            }
            match self.prepare_transaction_delta(&buf, &current) {
                Ok(candidate) => {
                    // Re-check the member's staged unique values against the
                    // image the earlier members already applied: a collision
                    // with a sibling's un-durable candidate is a violation of
                    // the declared rule, and the member exits the group with
                    // the same error a single statement would have returned.
                    if !merged.is_empty()
                        && let Some(violation) = self.check_member_unique(&candidate, &current, &merged)
                    {
                        if prepared.is_empty() {
                            exited.push((slot, MemberExit::Confirmed(violation)));
                        }
                        else {
                            exited.push((slot, MemberExit::CandidateDependent(violation)));
                        }
                        continue;
                    }
                    batch_changed.extend(buf.journal.keys.iter().cloned());
                    current_sequence = candidate.sequence;
                    current = Arc::clone(&candidate.image);
                    prepared.push((slot, candidate));
                }
                Err(error) => exited.push((slot, MemberExit::Confirmed(error.clone_for_fanout()))),
            }
        }
        let barrier_ok = self.flush_delta_group(&mut prepared, coordinator) && !barrier_failed;
        if wholesale_published {
            // A whole-image publish rewrote rows the cache cannot name a
            // change set for; the wholesale scope is the semantic necessity.
            self.unique_index.invalidate_wholesale();
        }
        // Receipts go out only now: a conflict verdict that depended on an
        // un-durable earlier candidate is confirmed by the same barrier that
        // made (or failed to make) that candidate durable.
        for (slot, exit) in exited {
            let outcome = match exit {
                MemberExit::Committed(sequence) => Ok(sequence),
                MemberExit::Confirmed(error) => Err(error),
                MemberExit::CandidateDependent(error) => {
                    if barrier_ok {
                        Err(error)
                    }
                    else {
                        Err(Error::CommitUnconfirmed { path: self.busy_path() })
                    }
                }
            };
            coordinator.deliver(&slot, outcome);
        }
        // Housekeeping every single commit performed, once for the group.
        self.finish_committed_txns(member_count);
    }

    /// Validate one member against the versioned conflict domain.
    ///
    /// Two sources, one question — "did anything this transaction depends on
    /// change after its base":
    ///
    /// - Durable publishes are named by the coordinator's [`ChangeIndex`], which
    ///   records each key's last-change sequence. Point reads, missing keys and
    ///   write keys compare that sequence exactly like a range walk does, so
    ///   `A → B → A` and `absent → inserted → deleted` conflict even though the
    /// bytes match the base . No byte comparison decides a conflict.
    /// - Candidates ahead of this member in the same group are not indexed until
    ///   the barrier runs, so the batch-local change set answers the same
    ///   question for them: a dependency on a sibling's staged key or range
    ///   conflicts here and is confirmed only when that sibling becomes durable.
    ///
    /// Expiry never enters this decision: a record's deadline is judged at the
    /// member's pinned snapshot clock by the read paths, so a record that
    /// expired between begin and commit is already invisible to both sides of
    /// the comparison .
    ///
    /// Returns the found sequence when the member must exit the group with a
    /// conflict.
    fn validate_member(&self, buf: &TxnBuffer, current_sequence: u64, batch_changed: &BTreeSet<String>) -> Option<u64> {
        if buf.journal.wholesale {
            return (current_sequence != buf.base_sequence).then_some(current_sequence);
        }
        {
            let changes = self.change_index.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if changes.wholesale_upto > buf.base_sequence {
                return Some(current_sequence);
            }
            for (start, end) in &buf.journal.ranges {
                if changes.range_changed(start, end.as_deref(), buf.base_sequence) {
                    return Some(current_sequence);
                }
            }
            for key in &buf.journal.keys {
                if changes.changed_after(key, buf.base_sequence) {
                    return Some(current_sequence);
                }
            }
            for key in &buf.journal.observed {
                if buf.journal.keys.contains(key) {
                    continue;
                }
                if changes.changed_after(key, buf.base_sequence) {
                    return Some(current_sequence);
                }
            }
            // Catalog dependencies : a DDL publish names the tables it
            // moved, and only a transaction whose journal touches one of them
            // depends on it. A write key, an observed point or an observed
            // range that intersects the table's row window all read or wrote
            // bytes whose layout, key name or rules the DDL changed; a
            // transaction that staged reserved metadata rows depends on the
            // whole catalog, so every table counts for it.
            if !changes.catalog.is_empty() {
                let meta_dependent = buf.metadata_dirty
                    || buf.journal.keys.iter().chain(buf.journal.observed.iter()).any(|key| key.starts_with(crate::engine::storage::snapshot::META_PREFIX));
                for (table, sequence) in &changes.catalog {
                    if *sequence <= buf.base_sequence {
                        continue;
                    }
                    if meta_dependent {
                        return Some(current_sequence);
                    }
                    let prefix = format!("{}{}/", database_formats::yy::row::ROW_PREFIX, table);
                    let upper = Self::prefix_upper_bound(&prefix);
                    let touched = buf.journal.keys.iter().any(|key| key.starts_with(&prefix))
                        || buf.journal.observed.iter().any(|key| key.starts_with(&prefix))
                        || buf.journal.ranges.iter().any(|(start, end)| {
                            upper.as_deref().is_none_or(|upper| start.as_str() < upper)
                                && end.as_ref().is_none_or(|end| end.as_str() > prefix.as_str())
                        });
                    if touched {
                        return Some(current_sequence);
                    }
                }
            }
        }
        // Earlier group candidates: durable-pending, so not in the index yet.
        for (start, end) in &buf.journal.ranges {
            let hit = match end {
                Some(end) => batch_changed.range(start.clone()..end.clone()).next().is_some(),
                None => batch_changed.range(start.clone()..).next().is_some(),
            };
            if hit {
                return Some(current_sequence);
            }
        }
        for key in &buf.journal.keys {
            if batch_changed.contains(key) {
                return Some(current_sequence);
            }
        }
        for key in &buf.journal.observed {
            if buf.journal.keys.contains(key) {
                continue;
            }
            if batch_changed.contains(key) {
                return Some(current_sequence);
            }
        }
        None
    }

    /// Run the single durability barrier for the prepared members, publish the
    /// merged image after it passes, and deliver every prepared member's
    /// receipt.
    ///
    /// Returns whether the batch's committed prefix is durable (`true` for an
    /// empty segment): the caller needs that answer to decide whether a
    /// candidate-dependent verdict it computed can be confirmed .
    fn flush_delta_group(&self, prepared: &mut Vec<(Arc<Slot>, PreparedDelta)>, coordinator: &CommitCoordinator) -> bool {
        let members = std::mem::take(prepared);
        if members.is_empty() {
            return true;
        }
        let final_image = Arc::clone(&members.last().expect("non-empty group").1.image);
        let outcome: Result<()> = match self.backend.as_ref() {
            Backend::File { database, .. } => {
                let items: Vec<DeltaCommit> = members.iter().map(|(_, candidate)| DeltaCommit { metadata: &candidate.metadata, delta: &candidate.delta, blob_refs: &[] }).collect();
                let mut database = database.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                database.commit_deltas(&items)
            }
            Backend::Memory { state: slot } => {
                let mut current = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                let previous = super::state_memory_bytes(&current);
                match self.ensure_state_fits_memory_budget(previous, &final_image) {
                    Ok(()) => {
                        *current = (*final_image).clone();
                        Ok(())
                    }
                    Err(error) => Err(error),
                }
            }
        };
        match outcome {
            Ok(()) => {
                // Publish after durable. A cold file connection has only a
                // sparse progressive image: installing it as the root would
                // make absent rows look deleted, so the mirror stays cold.
                if !final_image.partial_records {
                    self.install_root(Arc::clone(&final_image));
                }
                else if let Some(root) = self.pinned_image() {
                    let changes = final_image.records.overlay_owned();
                    let mut image = (*final_image).clone();
                    image.records = root.records.published(changes);
                    image.partial_records = false;
                    self.install_root(Arc::new(image));
                }
                // Fold the group's row moves into the shared unique-key cache
                // before any member observes its receipt, so a thread woken by
                // a commit never races a half-maintained cache .
                self.maintain_unique_index(&members, &final_image);
                for (slot, candidate) in members {
                    self.note_publish(candidate.keys.iter().cloned(), candidate.sequence);
                    coordinator.deliver(&slot, Ok(candidate.sequence));
                }
                true
            }
            Err(error) => {
                // Root stays untouched: no member of this batch is visible,
                // and every member learns the batch did not confirm. The
                // barrier's own error is handed to each member faithfully, and
                // an unconfirmed durability outcome keeps its dedicated variant
                // with this database's path .
                let unconfirmed = error.is_commit_unconfirmed();
                for (slot, _) in members {
                    let per_member = if unconfirmed {
                        Error::CommitUnconfirmed { path: self.busy_path() }
                    }
                    else {
                        error.clone_for_fanout()
                    };
                    coordinator.deliver(&slot, Err(per_member));
                }
                false
            }
        }
    }

    /// The active rule set: contract-derived constraints merged with the
    /// host-declared ones, the same combination both write frontends enforce.
    fn merged_constraints(&self, image: &super::State) -> Vec<database_types::TableUniqueConstraint> {
        let Some(contract) = image.resolved_contract.as_ref() else { return Vec::new() };
        let Ok(document) = database_query::local::constraints::from_contract(contract) else { return Vec::new() };
        database_query::local::constraints::merge(document, &image.unique_constraints)
    }

    /// Re-check one member's staged rows against the progressive image.
    ///
    /// The member's own current row is excluded by record key (a rewrite of a
    /// row is not a collision with its old self); everything else the image
    /// holds — root rows and the rows earlier group members applied — is fair
    /// game, and a hit returns the same [`database_types::Error::UniqueViolation`]
    /// a single statement would report.
    ///
    /// Row bytes that do not decode under the committing catalog are a
    /// structured failure, never a skip: silently passing over an unreadable
    /// row would let a duplicate through the only check that sees sibling
    /// candidates, so the member exits with [`Error::Corrupt`] instead.
    fn check_member_unique(&self, member: &PreparedDelta, progressive: &super::State, merged: &[database_types::TableUniqueConstraint]) -> Option<Error> {
        let contract = progressive.resolved_contract.as_ref()?;
        self.with_row_context(contract, || {
            for row in &member.rows {
                let Some(new_bytes) = &row.new else { continue };
                let applicable: Vec<&database_types::UniqueConstraint> =
                    merged.iter().filter(|candidate| candidate.table() == row.table).map(|candidate| candidate.constraint()).collect();
                if applicable.is_empty() {
                    continue;
                }
                let new_row = database_formats::yy::row::decode_current_row_for_table(&row.table, new_bytes)
                    .map_err(|_| Error::Corrupt("a committed row does not decode under the committing catalog"))?;
                let prefix = format!("{}{}/", database_formats::yy::row::ROW_PREFIX, row.table);
                let own_key = format!("{prefix}{}", row.pk);
                for (key, bytes) in progressive.records.range(&prefix, None) {
                    if !key.starts_with(prefix.as_str()) {
                        break;
                    }
                    if *key == own_key {
                        continue;
                    }
                    let existing = database_formats::yy::row::decode_current_row_for_table(&row.table, bytes)
                        .map_err(|_| Error::Corrupt("a committed row does not decode under the committing catalog"))?;
                    for constraint in &applicable {
                        if database_query::local::constraints::keys_conflict(constraint, &existing, &new_row) {
                            return Err(Error::UniqueViolation { table: row.table.clone(), constraint: constraint.name().to_owned(), columns: constraint.columns().to_vec() });
                        }
                    }
                }
            }
            Ok(())
        })
        .err()
    }

    /// Fold one committed group's row moves into the shared unique-key cache.
    ///
    /// Each member names the exact `(table, pk)` segments it moved, with the
    /// pre- and post-image bytes from its private journal. A warm table keeps
    /// its cache and only the moved segments change; a cold or foreign-basis
    /// table has no cached knowledge to corrupt and is left for the next
    /// complete write to rebuild. This is why a commit no longer drops the
    /// whole cache: the change set is known, so the scope is known .
    fn maintain_unique_index(&self, members: &[(Arc<Slot>, PreparedDelta)], image: &super::State) {
        let Some(contract) = image.resolved_contract.as_ref() else { return };
        let Ok(document) = database_query::local::constraints::from_contract(contract) else { return };
        let merged = database_query::local::constraints::merge(document, &image.unique_constraints);
        if merged.is_empty() {
            return;
        }
        let basis = super::query::schema_basis(image);
        let _ = self.with_row_context(contract, || {
            for (_, candidate) in members {
                for row in &candidate.rows {
                    let applicable: Vec<&database_types::UniqueConstraint> =
                        merged.iter().filter(|constraint| constraint.table() == row.table).map(|constraint| constraint.constraint()).collect();
                    if applicable.is_empty() {
                        continue;
                    }
                    // The journal carries encoded row bytes; decoding needs the
                    // row schema context entered above. Bytes that do not
                    // decode are not a row this cache can describe, so the
                    // table goes cold instead of keeping a half-truth.
                    let old = match &row.old {
                        Some(bytes) => match database_formats::yy::row::decode_current_row_for_table(&row.table, bytes) {
                            Ok(decoded) => Some(decoded),
                            Err(_) => {
                                self.unique_index.invalidate_tables(std::slice::from_ref(&row.table));
                                continue;
                            }
                        },
                        None => None,
                    };
                    let new = match &row.new {
                        Some(bytes) => match database_formats::yy::row::decode_current_row_for_table(&row.table, bytes) {
                            Ok(decoded) => Some(decoded),
                            Err(_) => {
                                self.unique_index.invalidate_tables(std::slice::from_ref(&row.table));
                                continue;
                            }
                        },
                        None => None,
                    };
                    self.unique_index.maintain_publish((basis.0.as_str(), basis.1), &row.table, &row.pk, old.as_ref(), new.as_ref(), &applicable);
                }
            }
            Ok(())
        });
    }
}

#[cfg(test)]
mod tests {
    use crate::engine::connection::{TxnBuffer, WriteTxn};

    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("yydb-group-unit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    /// Hand one prepared member to a batch the way `submit` does.
    fn member(buf: TxnBuffer) -> Arc<Slot> {
        Arc::new(Slot { request: Mutex::new(Some(buf)), outcome: Mutex::new(None), cv: Condvar::new() })
    }

    fn receipt(slot: &Arc<Slot>) -> Result<u64> {
        slot.outcome
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .expect("the leader delivers a receipt for every member it drains")
    }

    /// Detach a handle's buffer for the batch and release what `commit` would
    /// have released, so the handle's drop path stays inert.
    fn detach(txn: &mut WriteTxn) -> (TxnBuffer, u64) {
        let base_sequence = txn.buf.base_sequence;
        txn.finished = true;
        (std::mem::replace(&mut txn.buf, TxnBuffer::empty()), base_sequence)
    }

    /// : a conflict that rests on an earlier member's un-durable
    /// candidate is confirmed only when that candidate's barrier succeeds.
    ///
    /// Two writers stage the same key and ride one batch: the second one's
    /// verdict is necessarily candidate-dependent. With the batch barrier
    /// failing, neither receipt may claim a conflict — the candidate never
    /// became a committed fact, so both outcomes are `CommitUnconfirmed`.
    #[test]
    fn a_failed_barrier_never_confirms_a_candidate_dependent_conflict() {
        let dir = temp_dir("receipt");
        let conn = Connection::open_yydx(dir.join("main.yydx")).expect("open");
        conn.put("row/Counter/1", b"seed").expect("seed");

        let mut first = conn.begin_write().expect("begin first");
        first.put("row/Counter/1", b"first").expect("stage first");
        let mut second = conn.begin_write().expect("begin second");
        second.put("row/Counter/1", b"second").expect("stage second");
        let (first_buf, first_base) = detach(&mut first);
        let (second_buf, second_base) = detach(&mut second);
        let (first_slot, second_slot) = (member(first_buf), member(second_buf));

        conn.test_fail_next_publish_syncs(1);
        conn.process_commit_batch(vec![Arc::clone(&first_slot), Arc::clone(&second_slot)], &conn.group_commit);
        conn.release_txn_base(first_base);
        conn.release_txn_base(second_base);
        drop((first, second));

        let first_error = receipt(&first_slot).expect_err("the failed barrier confirms nothing");
        assert!(first_error.is_commit_unconfirmed(), "the barrier member itself reports an unknown outcome: {first_error:?}");
        let second_error = receipt(&second_slot).expect_err("the same-key sibling is not published either");
        assert!(
            second_error.is_commit_unconfirmed(),
            "a verdict resting on an un-durable candidate must not be delivered as a conflict: {second_error:?}"
        );
        assert!(conn.is_storage_frozen(), "an unknown durability outcome freezes the handle");
        conn.recover_storage().expect("recovery lifts the freeze");
        let recovered = conn.get("row/Counter/1").expect("read");
        assert!(
            recovered.as_deref() == Some(&b"seed"[..]) || recovered.as_deref() == Some(&b"first"[..]),
            "recovery must expose the complete pre-failure prefix or the first complete commit frame, got {recovered:?}"
        );
        assert_ne!(recovered.as_deref(), Some(&b"second"[..]), "the later same-key candidate must not partially publish");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// : point keys and write keys validate against the key's last-change
    /// sequence, not against its bytes.
    ///
    /// `A → B → A` leaves the bytes equal to the reader's base, and
    /// `absent → inserted → deleted` leaves them absent again; both moved the
    /// key, so both dependencies conflict. The same holds for a write key, and
    /// neither arm touches a range.
    #[test]
    fn a_point_dependency_that_returns_to_its_base_value_still_conflicts() {
        let dir = temp_dir("aba");
        let conn = Connection::open(dir.join("main.yydb")).expect("open");
        conn.put("row/k", b"A").expect("seed");
        conn.put("row/x", b"0").expect("seed");

        let mut reader = conn.begin_write().expect("begin reader");
        assert_eq!(reader.get("row/k").expect("read").as_deref(), Some(&b"A"[..]));
        reader.put("row/x", b"1").expect("stage");

        for value in [b"B".as_slice(), b"A".as_slice()] {
            let mut flip = conn.begin_write().expect("begin flip");
            flip.put("row/k", value).expect("stage flip");
            flip.commit().expect("flip commits as a narrowed delta publish");
        }
        assert_eq!(conn.get("row/k").expect("read").as_deref(), Some(&b"A"[..]), "the bytes are back at the reader's base value");

        let error = reader.commit().expect_err("a versioned point dependency must conflict even when the bytes returned");
        assert!(matches!(error, Error::TransactionConflict { .. }), "got {error:?}");

        // Missing key arm: absent → inserted → deleted.
        let mut absent = conn.begin_write().expect("begin absent");
        assert_eq!(absent.get("row/gone").expect("read"), None);
        absent.put("row/y", b"1").expect("stage");
        let mut insert = conn.begin_write().expect("begin insert");
        insert.put("row/gone", b"temp").expect("stage insert");
        insert.commit().expect("insert commits");
        let mut remove = conn.begin_write().expect("begin remove");
        remove.delete("row/gone").expect("stage delete");
        remove.commit().expect("delete commits");
        assert_eq!(conn.get("row/gone").expect("read"), None, "the key is absent again");

        let error = absent.commit().expect_err("a missing-key dependency must conflict after an insert and delete");
        assert!(matches!(error, Error::TransactionConflict { .. }), "got {error:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
