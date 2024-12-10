//! Group commit coordinator (§17.5.1 / §17.5.2, §17.6 WP3).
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

use super::{transaction::read_in_image, Backend, Connection, TxnBuffer};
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
    cv: Condvar,
}

#[derive(Default)]
struct CoordinatorState {
    leader_running: bool,
    queue: VecDeque<Arc<Slot>>,
}

/// One commit handed from its thread to the leader.
struct Slot {
    request: Mutex<Option<TxnBuffer>>,
    outcome: Mutex<Option<Result<u64>>>,
}

impl CommitCoordinator {
    /// Hand one prepared transaction to the coordinator and wait for its
    /// receipt. The leader runs the whole group pipeline (including its own
    /// member); followers park until the leader delivers.
    pub(crate) fn submit(&self, conn: &Connection, buf: TxnBuffer) -> Result<u64> {
        let slot = Arc::new(Slot { request: Mutex::new(Some(buf)), outcome: Mutex::new(None) });
        let is_leader = {
            let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.leader_running && state.queue.len() >= MAX_QUEUE {
                drop(state);
                // The transaction never joined a group: release its slot in
                // the active set and let the caller retry (§17.5.2 backpressure).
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
                outcome = self.cv.wait(outcome).unwrap_or_else(|poisoned| poisoned.into_inner());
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
            // behind a continuous commit stream (§17.5.2). The pipeline shape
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
        self.cv.notify_all();
    }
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
        let mut current = match self.current_image() {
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
        // unique values are re-checked against it here (§17.4, §17.5.1).
        let merged = self.merged_constraints(&current);
        // Keys moved by earlier passing members of this group. They are not in
        // the conflict index until the barrier runs, so the batch-local set is
        // what makes "later members see earlier candidates" true for ranges.
        let mut batch_changed: BTreeSet<String> = BTreeSet::new();
        let mut prepared: Vec<(Arc<Slot>, PreparedDelta)> = Vec::new();
        let mut exited: Vec<(Arc<Slot>, Result<u64>)> = Vec::new();
        let mut wholesale_published = false;
        for (slot, buf) in members {
            // Validate against the progressive image: root plus the members
            // ahead of this one.
            if let Some(found) = self.validate_member(&buf, &current, current_sequence, &batch_changed) {
                exited.push((slot, Err(Error::TransactionConflict { expected: buf.base_sequence, found })));
                continue;
            }
            if buf.journal.wholesale {
                // A whole-image publish is its own barrier segment; flush the
                // delta members collected ahead of it first, in order. The
                // member carries the next sequence of the group's progressive
                // view, never its own base (§17.2).
                self.flush_delta_group(&mut prepared, coordinator);
                match self.write_state_at(&buf.state, current_sequence + 1) {
                    Ok(sequence) => {
                        current_sequence = sequence;
                        wholesale_published = true;
                        exited.push((slot, Ok(sequence)));
                    }
                    Err(error) => exited.push((slot, Err(error.clone_for_fanout()))),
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
                        exited.push((slot, Err(violation)));
                        continue;
                    }
                    batch_changed.extend(buf.journal.keys.iter().cloned());
                    current_sequence = candidate.sequence;
                    current = Arc::clone(&candidate.image);
                    prepared.push((slot, candidate));
                }
                Err(error) => exited.push((slot, Err(error.clone_for_fanout()))),
            }
        }
        self.flush_delta_group(&mut prepared, coordinator);
        if wholesale_published {
            // A whole-image publish rewrote rows the cache cannot name a
            // change set for; the wholesale scope is the semantic necessity.
            self.unique_index.invalidate_wholesale();
        }
        // Receipts go out only now: a conflict verdict that depended on an
        // un-durable earlier candidate is confirmed by the same barrier that
        // made (or failed to make) that candidate durable.
        for (slot, outcome) in exited {
            coordinator.deliver(&slot, outcome);
        }
        // Housekeeping every single commit performed, once for the group.
        self.finish_committed_txns(member_count);
        // §17.6 WP3: a read view pinned past the host's budget must not defer
        // folding; the leader enforces it here, under the publish lock, after
        // every member of this batch already holds its receipt.
        self.enforce_read_view_budget();
    }

    /// Validate one member against the progressive group image.
    ///
    /// Returns the found sequence when the member must exit the group with a
    /// conflict. Same checks as the old inline validation, plus the batch-local
    /// change set for ranges the index does not know about yet. Every expiry
    /// verdict uses the member's pinned snapshot clock — the same instant its
    /// reads and journal pre-images were taken at — so a record expiring between
    /// begin and commit never flips the validation answer mid-transaction
    /// (§17.2).
    fn validate_member(&self, buf: &TxnBuffer, current: &super::State, current_sequence: u64, batch_changed: &BTreeSet<String>) -> Option<u64> {
        let now = buf.snapshot_now;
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
                // Earlier group candidates are durable-pending, not indexed
                // yet: check them here so a range observed by this member that
                // an earlier candidate touched still conflicts.
                let hit = match end {
                    Some(end) => batch_changed.range(start.clone()..end.clone()).next().is_some(),
                    None => batch_changed.range(start.clone()..).next().is_some(),
                };
                if hit {
                    return Some(current_sequence);
                }
            }
        }
        for key in &buf.journal.keys {
            let expected = buf.journal.prior.get(key).map(Vec::as_slice);
            let found = read_in_image(current, key, now).map(Vec::as_slice);
            if found != expected {
                return Some(current_sequence);
            }
        }
        for key in &buf.journal.observed {
            if buf.journal.keys.contains(key) {
                continue;
            }
            let expected = read_in_image(&buf.base, key, now).map(Vec::as_slice);
            let found = read_in_image(current, key, now).map(Vec::as_slice);
            if found != expected {
                return Some(current_sequence);
            }
        }
        None
    }

    /// Run the single durability barrier for the prepared members, publish the
    /// merged image after it passes, and deliver every member's receipt.
    fn flush_delta_group(&self, prepared: &mut Vec<(Arc<Slot>, PreparedDelta)>, coordinator: &CommitCoordinator) {
        let members = std::mem::take(prepared);
        if members.is_empty() {
            return;
        }
        let final_image = Arc::clone(&members.last().expect("non-empty group").1.image);
        let outcome: Result<()> = match self.backend.as_ref() {
            Backend::File { database, .. } => {
                let items: Vec<DeltaCommit> = members.iter().map(|(_, candidate)| DeltaCommit { metadata: &candidate.metadata, delta: &candidate.delta, blob_refs: &[] }).collect();
                let mut database = database.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                database.commit_deltas(&items)
            }
            Backend::Memory { state: slot } => {
                *slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = (*final_image).clone();
                Ok(())
            }
        };
        match outcome {
            Ok(()) => {
                // Publish after durable: one root install for the merged group.
                self.install_root(Arc::clone(&final_image));
                // Fold the group's row moves into the shared unique-key cache
                // before any member observes its receipt, so a thread woken by
                // a commit never races a half-maintained cache (§17.4).
                self.maintain_unique_index(&members, &final_image);
                for (slot, candidate) in members {
                    self.note_publish(candidate.keys.iter().cloned(), candidate.sequence);
                    coordinator.deliver(&slot, Ok(candidate.sequence));
                }
            }
            Err(error) => {
                // Root stays untouched: no member of this batch is visible,
                // and every member learns the batch did not confirm. The
                // barrier's own error is handed to each member faithfully, and
                // an unconfirmed durability outcome keeps its dedicated variant
                // with this database's path (§17.5.2).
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
    /// a single statement would report. Bytes that do not decode as a row of
    /// the table are left to the statement-time path that produced them; the
    /// re-check only adds the sibling-candidate dimension it cannot see there.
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
                let Ok(new_row) = database_formats::yy::row::decode_current_row_for_table(&row.table, new_bytes) else { continue };
                let prefix = format!("{}{}/", database_formats::yy::row::ROW_PREFIX, row.table);
                let own_key = format!("{prefix}{}", row.pk);
                for (key, bytes) in progressive.records.range(&prefix, None) {
                    if !key.starts_with(prefix.as_str()) {
                        break;
                    }
                    if *key == own_key {
                        continue;
                    }
                    let Ok(existing) = database_formats::yy::row::decode_current_row_for_table(&row.table, bytes) else { continue };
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
    /// whole cache: the change set is known, so the scope is known (§17.4).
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
