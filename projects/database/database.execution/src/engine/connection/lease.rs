use crate::engine::{Batch, CommitSequence, LeaseExpectation, LeaseToken, ReleaseOutcome, Result, kv::lease};
use database_query::local::ReadWindow;

use super::Connection;

fn exact_window(key: &str) -> ReadWindow {
    ReadWindow { start: key.to_owned(), end: Some(format!("{key}\0")) }
}

fn lease_windows(key: &str, fencing: bool) -> Vec<ReadWindow> {
    let mut windows = vec![exact_window(&lease::lease_record_key(key))];
    if fencing {
        windows.push(exact_window(lease::META_FENCING));
    }
    windows
}

impl Connection {
    /// Claim a lease on `key` for `worker_id`.
    pub fn claim_lease(
        &self,
        key: &str,
        worker_id: &str,
        lease_duration: std::time::Duration,
        expectation: LeaseExpectation,
    ) -> Result<LeaseToken> {
        let _guard = self.commit_lock.lock().unwrap_or_else(|p| p.into_inner());
        let token = std::cell::RefCell::new(None);
        self.mutate_narrowed_write(
            None,
            |_, _| Ok((Some(lease_windows(key, true)), ())),
            |state, ()| {
                let next = lease::claim_lease(&mut state.records, key, worker_id, lease_duration.as_millis() as u64, expectation)?;
                *token.borrow_mut() = Some(next);
                Ok(())
            },
        )?;
        Ok(token.into_inner().expect("successful claim stores a token"))
    }

    /// Extend the lease deadline for an active token.
    pub fn renew_lease(&self, token: &LeaseToken, new_lease_until: u64) -> Result<()> {
        let _guard = self.commit_lock.lock().unwrap_or_else(|p| p.into_inner());
        self.mutate_narrowed_write(
            None,
            |_, _| Ok((Some(lease_windows(&token.key, false)), ())),
            |state, ()| lease::renew_lease(&mut state.records, token, new_lease_until),
        )?;
        Ok(())
    }

    /// Release a lease with a store-visible outcome.
    pub fn release_lease(&self, token: &LeaseToken, outcome: ReleaseOutcome) -> Result<()> {
        let _guard = self.commit_lock.lock().unwrap_or_else(|p| p.into_inner());
        self.mutate_narrowed_write(
            None,
            |_, _| Ok((Some(lease_windows(&token.key, false)), ())),
            |state, ()| lease::release_lease(&mut state.records, token, outcome),
        )?;
        Ok(())
    }

    /// Apply `batch` only when `token` matches the active claim.
    pub fn commit_with_lease(&self, token: &LeaseToken, batch: Batch) -> Result<CommitSequence> {
        let _guard = self.commit_lock.lock().unwrap_or_else(|p| p.into_inner());
        let keys: Vec<String> = batch.changes.iter().map(|(key, _)| key.clone()).collect();
        let mut windows = lease_windows(&token.key, false);
        windows.extend(keys.iter().map(|key| exact_window(key)));
        self.mutate_narrowed_write(
            None,
            |_, _| Ok((Some(windows), ())),
            |state, ()| {
                lease::verify_token(&state.records, token)?;
                for (key, value) in &batch.changes {
                    match value {
                        Some(bytes) => {
                            state.records.insert(key.clone(), bytes.clone());
                        }
                        None => {
                            state.records.remove(key);
                        }
                    }
                }
                lease::release_lease(&mut state.records, token, ReleaseOutcome::Requeue)?;
                Ok(())
            },
        )
    }

    /// Read the active lease deadline for `key`, if any.
    pub fn lease_until_millis(&self, key: &str) -> Result<Option<u64>> {
        let _guard = self.commit_lock.lock().unwrap_or_else(|p| p.into_inner());
        let metadata = self.read_state_metadata()?;
        let window = exact_window(&lease::lease_record_key(key));
        let state = self.read_state_window_with_metadata(&window, metadata)?;
        lease::lease_until(&state.records, key)
    }
}
