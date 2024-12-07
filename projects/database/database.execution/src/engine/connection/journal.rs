use crate::engine::{Result, journal::JournalMode, storage::doctor};

use super::{Backend, Connection};

impl Connection {
    /// Current journal mode (`delete` or `wal`). In-memory is always `delete`.
    pub fn journal_mode(&self) -> JournalMode {
        match self.backend.as_ref() {
            Backend::File { database, .. } => database.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).journal_mode(),
            Backend::Memory { .. } => JournalMode::Delete,
        }
    }

    /// Switch journal mode. Enabling WAL creates sidecars; disabling WAL
    /// checkpoints then removes `{db}-wal` / `{db}-shm`.
    pub fn set_journal_mode(&self, mode: JournalMode) -> Result<()> {
        match self.backend.as_ref() {
            Backend::Memory { .. } => Ok(()),
            Backend::File { database, .. } => database.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).set_journal_mode(mode),
        }
    }

    /// Fold WAL frames into the main file and truncate `-wal` / reset `-shm`.
    ///
    /// No-op when not in WAL mode or when there is nothing to fold.
    pub fn checkpoint(&self) -> Result<()> {
        let _guard = self.commit_lock.lock().unwrap_or_else(|p| p.into_inner());
        match self.backend.as_ref() {
            Backend::Memory { .. } => Ok(()),
            Backend::File { database, .. } => {
                if self.journal_mode() != JournalMode::Wal {
                    return Ok(());
                }
                let mut database = database.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                let mut state = crate::engine::storage::snapshot::state_from_snapshot(&database.snapshot()?, &self.contract_cache)?;
                doctor::record_checkpoint(&mut state.records);
                let next = crate::engine::storage::snapshot::snapshot_from_state(&state)?;
                database.commit(&next, &[])?;
                // This publish rewrites metadata without advancing the commit
                // sequence (the checkpoint counter is not a content change the
                // fencing base must see), so the metadata cache keyed by that
                // sequence cannot stay, and the committed mirror no longer
                // matches the durable image either.
                *self.metadata_cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
                self.invalidate_root();
                database.checkpoint()
            }
        }
    }

    /// Number of committed frames recorded in `-shm` (0 if absent).
    pub fn wal_frame_count(&self) -> Result<u32> {
        match self.backend.as_ref() {
            Backend::File { database, .. } => database.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).wal_frame_count(),
            Backend::Memory { .. } => Ok(0),
        }
    }

    /// Uncheckpointed WAL bytes on disk (0 on the memory backend).
    pub fn wal_bytes(&self) -> u64 {
        match self.backend.as_ref() {
            Backend::File { database, .. } => database.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).wal_bytes(),
            Backend::Memory { .. } => 0,
        }
    }
}
