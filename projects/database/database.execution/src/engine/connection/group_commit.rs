//! Group commit coordinator (§17.5.1 / §17.5.2, §17.6 WP3).
//!
//! Three responsibilities, three stages, one pipeline:
//!
//! - **Collection.** The first committer to reach an idle coordinator becomes
//!   the leader; later arrivals enqueue on the same coordinator and park on the
//!   condvar until their receipt. The queue is bounded: at most `MAX_GROUP`
//!   transactions ride one barrier, at most `MAX_QUEUE` committers wait. An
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

/// Maximum transactions one barrier publishes.
const MAX_GROUP: usize = 64;
/// Maximum committers allowed to wait for a group.
const MAX_QUEUE: usize = 1024;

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
        // The leader holds the database-wide publish lock across the whole
        // pipeline, exactly as the old single-transaction commit did, so
        // non-transaction publishes (DDL, leases, raw KV) serialize with
        // groups. Followers never take this lock; they park on the queue.
        let _guard = conn.commit_lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            let batch = {
                let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                if state.queue.is_empty() {
                    state.leader_running = false;
                    return;
                }
                // A group that filled up leaves the remainder for the next
                // batch: over-cap arrivals go to a later group, never a
                // silent self-group.
                let take = state.queue.len().min(MAX_GROUP);
                state.queue.drain(..take).collect::<Vec<_>>()
            };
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
                    coordinator.deliver(&slot, Err(redeliver(&error)));
                }
                self.finish_committed_txns(member_count);
                return;
            }
        };
        let mut current_sequence = lease::read_u64_meta(&current.records, lease::META_COMMIT_SEQ);
        // Keys moved by earlier passing members of this group. They are not in
        // the conflict index until the barrier runs, so the batch-local set is
        // what makes "later members see earlier candidates" true for ranges.
        let mut batch_changed: BTreeSet<String> = BTreeSet::new();
        let mut prepared: Vec<(Arc<Slot>, PreparedDelta)> = Vec::new();
        let mut exited: Vec<(Arc<Slot>, Result<u64>)> = Vec::new();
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
                        exited.push((slot, Ok(sequence)));
                    }
                    Err(error) => exited.push((slot, Err(redeliver(&error)))),
                }
                if let Some(image) = self.pinned_image() {
                    current = image;
                }
                continue;
            }
            match self.prepare_transaction_delta(&buf, &current) {
                Ok(candidate) => {
                    batch_changed.extend(buf.journal.keys.iter().cloned());
                    current_sequence = candidate.sequence;
                    current = Arc::clone(&candidate.image);
                    prepared.push((slot, candidate));
                }
                Err(error) => exited.push((slot, Err(redeliver(&error)))),
            }
        }
        self.flush_delta_group(&mut prepared, coordinator);
        // Receipts go out only now: a conflict verdict that depended on an
        // un-durable earlier candidate is confirmed by the same barrier that
        // made (or failed to make) that candidate durable.
        for (slot, outcome) in exited {
            coordinator.deliver(&slot, outcome);
        }
        // Housekeeping every single commit performed, once for the group.
        self.unique_index.invalidate_all();
        self.finish_committed_txns(member_count);
    }

    /// Validate one member against the progressive group image.
    ///
    /// Returns the found sequence when the member must exit the group with a
    /// conflict. Same checks as the old inline validation, plus the batch-local
    /// change set for ranges the index does not know about yet.
    fn validate_member(&self, buf: &TxnBuffer, current: &super::State, current_sequence: u64, batch_changed: &BTreeSet<String>) -> Option<u64> {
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
            let found = read_in_image(current, key).map(Vec::as_slice);
            if found != expected {
                return Some(current_sequence);
            }
        }
        for key in &buf.journal.observed {
            if buf.journal.keys.contains(key) {
                continue;
            }
            let expected = read_in_image(&buf.base, key).map(Vec::as_slice);
            let found = read_in_image(current, key).map(Vec::as_slice);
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
                for (slot, candidate) in members {
                    self.note_publish(candidate.keys.iter().cloned(), candidate.sequence);
                    coordinator.deliver(&slot, Ok(candidate.sequence));
                }
            }
            Err(error) => {
                // Root stays untouched: no member of this batch is visible,
                // and every member learns the batch did not confirm.
                let unconfirmed = error.is_commit_unconfirmed();
                let message = error.to_string();
                for (slot, _) in members {
                    let per_member = if unconfirmed {
                        Error::CommitUnconfirmed { path: self.busy_path() }
                    }
                    else {
                        Error::Io(std::io::Error::other(message.clone()))
                    };
                    coordinator.deliver(&slot, Err(per_member));
                }
            }
        }
    }

}

/// Rebuild an error for one member of a fan-out. `Error` is not `Clone`, and
/// the two shapes a group can carry are both reconstructible; anything else
/// keeps its display text as an I/O failure.
fn redeliver(error: &Error) -> Error {
    match error {
        Error::SessionClosed => Error::SessionClosed,
        Error::CommitUnconfirmed { path } => Error::CommitUnconfirmed { path: path.clone() },
        other => Error::Io(std::io::Error::other(other.to_string())),
    }
}
