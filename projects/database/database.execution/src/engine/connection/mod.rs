//! [`Connection`] open paths, storage backends, and state I/O.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use crate::engine::{
    Error, Result, SchemaVersion,
    journal::{OpenFlags, shm_path, wal_path},
    objects::ObjectStore,
    storage::snapshot,
    udf::UdfSubsystem,
};
use database_storage::local::{Database, snapshot_from_main_bytes, snapshot_to_main_bytes};

mod backup;
mod compact;
mod doctor;
mod journal;
mod kv;
mod lease;
mod objects_api;
mod query;
mod schema_api;
mod state;
mod transaction;
mod udf;

pub use query::{ClockQuality, ClockSource, PlanOutcome, ReadProfile};
pub use schema_api::{CatalogDefinition, MigrationMode};

#[derive(Debug, Default, Clone)]
pub(crate) struct State {
    pub(crate) schema: Option<SchemaVersion>,
    pub(crate) identity_history: Option<schema_types::IdentityHistory>,
    pub(crate) resolved_contract: Option<std::sync::Arc<schema_types::ResolvedContract>>,
    pub(crate) records: BTreeMap<String, Vec<u8>>,
    pub(crate) unique_constraints: Vec<database_types::TableUniqueConstraint>,
    /// Layouts of earlier catalog revisions retained by a deferred migration.
    pub(crate) layout_history: BTreeMap<u32, database_formats::yy::row::RowSchemaDirectory>,
}

/// Record keys one open transaction wrote, the dependencies it observed, and
/// whether its change set is exact.
///
/// Every statement that can name the record windows it reaches contributes the
/// keys it held before and after running, together with the bytes the
/// transaction snapshot held for them the first time they were touched.
/// Commit diffs the final transaction state against that first pre-image, so
/// publishing never has to read the durable image for those keys again. A
/// transaction that ever falls back to a whole-state write, restores a
/// savepoint, or publishes on a layout where keys cannot express the change
/// marks itself `wholesale`, and `commit` publishes the whole state instead of
/// a delta.
///
/// Beyond the write set, the journal carries the serializable dependency
/// record (§17.4): point-read keys whose durable value must not have moved,
/// and the logical ranges narrowed reads actually observed, validated against
/// the coordinator's [`ChangeIndex`] at commit time.
#[derive(Debug, Default)]
pub(crate) struct TxnJournal {
    pub(crate) keys: BTreeSet<String>,
    /// First pre-image of a touched key. A key missing here was absent from the
    /// image when the transaction first wrote it.
    pub(crate) prior: BTreeMap<String, Vec<u8>>,
    pub(crate) wholesale: bool,
    /// Keys a read inside the transaction observed without writing. Their
    /// durable value at commit time must equal what the transaction base held.
    pub(crate) observed: BTreeSet<String>,
    /// Logical key ranges a narrowed read observed, as `(start, end)`.
    pub(crate) ranges: Vec<(String, Option<String>)>,
}

impl TxnJournal {
    /// Register one observed read window as a dependency of the transaction.
    pub(crate) fn record_range(&mut self, window: &database_query::local::ReadWindow) {
        let inner = (window.start.as_str(), window.end.as_deref());
        // Keep the range list from growing quadratically on repeated scans of
        // the same window: a new range that covers an existing one replaces it.
        if self.ranges.iter().any(|existing| covers((existing.0.as_str(), existing.1.as_deref()), inner)) {
            return;
        }
        self.ranges.retain(|existing| !covers(inner, (existing.0.as_str(), existing.1.as_deref())));
        self.ranges.push((window.start.clone(), window.end.clone()));
    }
}

/// Whether read range `outer` covers read range `inner`.
fn covers(outer: (&str, Option<&str>), inner: (&str, Option<&str>)) -> bool {
    if outer.0 > inner.0 {
        return false;
    }
    match (outer.1, inner.1) {
        // An unbounded inner range is only covered by an unbounded outer one.
        (_, None) => outer.1.is_none(),
        // An unbounded outer range covers any bounded inner range.
        (None, Some(_)) => true,
        (Some(outer_end), Some(inner_end)) => outer_end >= inner_end,
    }
}

pub(crate) enum Backend {
    File { path: PathBuf, database: Mutex<Database> },
    Memory { state: Mutex<State> },
}

/// Private state of one open write transaction.
///
/// The buffer holds the state the transaction started from with its own
/// writes applied in place, the dependency journal the coordinator validates
/// at commit, and the savepoint stack. It is reachable only through the
/// owning [`WriteTxn`] handle, so a staged transaction can never leak into
/// another session's reads.
#[derive(Debug)]
pub(crate) struct TxnBuffer {
    pub(crate) state: State,
    pub(crate) journal: TxnJournal,
    /// Named savepoint snapshots, innermost last.
    pub(crate) savepoints: Vec<(String, State)>,
    pub(crate) base_sequence: u64,
}

/// An explicit write transaction owned by its handle (§17.2).
///
/// Created by [`Connection::begin_write`]. The handle may be moved to another
/// thread; statements run through it against the private buffer, and
/// [`Self::commit`] / [`Self::rollback`] consume it. Dropping the handle
/// without either discards the private changes.
pub struct WriteTxn {
    pub(crate) conn: Connection,
    pub(crate) buf: TxnBuffer,
    /// Set once the coordinator has taken the transaction (commit, rollback or
    /// conflict), so `Drop` only recovers state that was never accepted.
    pub(crate) finished: bool,
}

/// A committed read view pinned to one database version (§17.2).
///
/// Created by [`Connection::read_view`]. Every query through the handle reads
/// the durable image; [`Self::sequence`] reports the commit version the view
/// was taken at, which is the identity a host caches results under so a late
/// stale response can never overwrite a newer cached version.
pub struct ReadView {
    pub(crate) conn: Connection,
    pub(crate) sequence: u64,
}

/// Runtime conflict index of the commit coordinator (§17.4).
///
/// Every publish records the keys it changed together with the commit sequence
/// that carried them, so a write transaction can validate its observed ranges
/// against "was anything in this range changed after my base" without keeping
/// a second copy of the rows. A publish that cannot name its changed keys (a
/// whole-image rebuild) raises `wholesale_upto` instead: every range observed
/// before that sequence is then conservatively treated as changed.
///
/// The index lives only in this process. It starts empty after a reopen
/// because no transaction survives a restart, and it is pruned whenever no
/// write transaction is in flight.
#[derive(Debug, Default)]
pub(crate) struct ChangeIndex {
    /// Record key → last commit sequence that changed it.
    pub(crate) last: BTreeMap<String, u64>,
    /// Every key changed at or below this sequence through a wholesale publish.
    pub(crate) wholesale_upto: u64,
}

impl ChangeIndex {
    /// Record that `keys` changed at `sequence`.
    pub(crate) fn record(&mut self, keys: impl IntoIterator<Item = String>, sequence: u64) {
        for key in keys {
            self.last.insert(key, sequence);
        }
    }

    /// Fold the whole image into `sequence`: no range stays provably unchanged.
    pub(crate) fn wholesale(&mut self, sequence: u64) {
        self.last.clear();
        self.wholesale_upto = sequence;
    }

    /// Whether any recorded change inside `[start, end)` landed after `base`.
    pub(crate) fn range_changed(&self, start: &str, end: Option<&str>, base: u64) -> bool {
        if self.wholesale_upto > base {
            return true;
        }
        let walk = match end {
            Some(end) => self.last.range(start.to_owned()..end.to_owned()),
            None => self.last.range(start.to_owned()..),
        };
        walk.map(|(_, sequence)| *sequence).any(|sequence| sequence > base)
    }

    /// Drop entries no live transaction can consult anymore.
    pub(crate) fn prune(&mut self, floor: u64) {
        self.last.retain(|_, sequence| *sequence > floor);
    }
}

pub(crate) fn is_yydx_main_path(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()) == Some("yydx")
}

/// Stable database id for process-local in-memory pagers.
pub(crate) fn in_memory_database_id() -> [u8; 16] {
    [0xAA, 0xBB, 0xCC, 0xDD, 0, 0, 0, 0, 0x40, 0, 0x80, 0, 0, 0, 0, 1]
}

/// A connection to a 本地 database (file-backed or in-memory).
///
/// Embedded `Connection` handle. DDL and query language are **VOS**.
/// UDFs are process-local and are **not** persisted in the `.yydb` file.
/// Binary payloads use [`ObjectStore`](crate::engine::ObjectStore) (`YYBB` `.blob` segments).
///
/// # Concurrency model (§17)
///
/// A `Connection` is a shareable resource handle: reads never serialize on a
/// connection-wide lock, and there is no connection-level transaction slot.
/// Explicit write transactions live in the [`WriteTxn`](transaction::WriteTxn)
/// handle returned by [`Connection::begin_write`], and pinned committed reads
/// run through the [`ReadView`](transaction::ReadView) returned by
/// [`Connection::read_view`]. One commit coordinator (`commit_lock` plus the
/// [`ChangeIndex`]) orders validation and publication so independent
/// transactions on disjoint keys can all commit.
pub struct Connection {
    pub(crate) backend: std::sync::Arc<Backend>,
    /// Orders commit validation and publication. Reads never take this lock;
    /// only writes that publish durable state do.
    pub(crate) commit_lock: std::sync::Arc<Mutex<()>>,
    /// Runtime conflict index maintained by the commit coordinator.
    pub(crate) change_index: std::sync::Arc<Mutex<ChangeIndex>>,
    /// Live write transactions on this database. The change index may only be
    /// pruned while this is zero, because an open transaction still validates
    /// against it.
    pub(crate) active_txns: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Decoded contract of the current schema basis.
    ///
    /// Every statement reads metadata, and decoding the contract JSON on each
    /// read costs more than the record lookup itself. The cache is keyed by the
    /// same schema basis that drift detection uses, so a schema change misses it
    /// and a stale contract can never be served.
    pub(crate) contract_cache: crate::engine::storage::snapshot::ContractCache,
    /// Decoded reserved metadata of the durable image, keyed by its commit
    /// sequence.
    ///
    /// Every statement reads metadata before it can plan, and decoding the
    /// schema, identity ledger and unique rules from the chunked rows costs
    /// more than the point read that follows. The commit sequence is bumped by
    /// every publish, so a row holding only that counter identifies the whole
    /// metadata image: a matching sequence means the cached decode is exactly
    /// what a full metadata read would produce. The one publisher that rewrites
    /// metadata without advancing the sequence (the WAL checkpoint counter)
    /// clears this cache instead.
    pub(crate) metadata_cache: Mutex<Option<(u64, std::sync::Arc<State>)>>,
    /// Prepared read plans keyed by (dialect, source) and schema basis.
    ///
    /// A server runs the same statement text per request; re-parsing and
    /// re-lowering it every time costs more than the window read. An entry is
    /// only served while its schema basis still matches, so a migration misses
    /// the cache instead of serving a plan for the old schema.
    pub(crate) prepared_cache:
        Mutex<HashMap<(database_query::local::Dialect, String), (String, u64, database_query::local::PreparedStatement)>>,
    /// Parsed and expanded parameterized VOS writes keyed by source and schema
    /// basis.
    pub(crate) bound_write_cache: Mutex<HashMap<String, (String, u64, database_query::local::ParsedVosWrite)>>,
    /// Connection-wide unique-key index maintained by VOS writes.
    ///
    /// Shared with derived sessions so one server's sessions do not each pay a
    /// rebuild. Every path that changes rows without maintaining it (SQL
    /// statements, raw record writes, rollbacks, schema changes) invalidates it,
    /// so a stale entry can never hide a duplicate.
    pub(crate) unique_index: std::sync::Arc<database_query::local::constraints::UniqueIndex>,
    /// Retained row-layout revisions shared by every session of this database.
    ///
    /// A deferred migration publishes a new revision without rewriting existing
    /// rows; reads must therefore resolve older revisions from this registry.
    pub(crate) layout_history:
        std::sync::Arc<Mutex<BTreeMap<u32, database_formats::yy::row::RowSchemaDirectory>>>,
    pub(crate) udfs: Mutex<UdfSubsystem>,
    pub(crate) objects: std::sync::Arc<ObjectStore>,
    pub(crate) closed: std::sync::Arc<AtomicBool>,
    /// When set, every write publishes through the full rebuild path instead of
    /// the incremental narrowing. Test-only: it exists so a suite can prove the
    /// two publication paths produce the same durable state.
    pub(crate) full_publish: std::sync::Arc<AtomicBool>,
}

impl Connection {
    /// Open (or create) a database at `path` with delete journal mode.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_flags(path, OpenFlags::new())
    }

    /// Open (or create) a `.yydx` main file with sibling `<stem>-objects/` blob root.
    pub fn open_yydx(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if path.extension().and_then(|ext| ext.to_str()) != Some("yydx") {
            return Err(Error::Unsupported("open_yydx requires a .yydx main file path"));
        }
        Self::open(path)
    }

    /// Open (or create) a database with explicit [`OpenFlags`].
    pub fn open_with_flags(path: impl AsRef<Path>, flags: OpenFlags) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let database = Database::open(&path, flags.journal_mode)?;
        let connection = Self {
            commit_lock: std::sync::Arc::new(Mutex::new(())),
            change_index: std::sync::Arc::new(Mutex::new(ChangeIndex::default())),
            active_txns: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            contract_cache: Default::default(),
            metadata_cache: Mutex::new(None),
            prepared_cache: Mutex::new(HashMap::new()),
            bound_write_cache: Mutex::new(HashMap::new()),
            unique_index: std::sync::Arc::new(database_query::local::constraints::UniqueIndex::new()),
            layout_history: std::sync::Arc::new(Mutex::new(BTreeMap::new())),
            backend: std::sync::Arc::new(Backend::File { path: path.clone(), database: Mutex::new(database) }),
            udfs: Mutex::new(UdfSubsystem::default()),
            objects: std::sync::Arc::new(if is_yydx_main_path(&path) {
                ObjectStore::open_yydx_blob_root(ObjectStore::yydx_objects_root(&path))?
            }
            else {
                ObjectStore::open_ephemeral()
            }),
            closed: std::sync::Arc::new(AtomicBool::new(false)),
            full_publish: std::sync::Arc::new(AtomicBool::new(false)),
        };
        // `Database::open` already replays a leftover WAL, so opening only reads
        // the reserved metadata and the lease window instead of every record.
        connection.reconcile_leases_on_open()?;
        connection.sync_layout_history()?;
        Ok(connection)
    }

    /// Open a private in-memory database (useful for tests).
    pub fn open_in_memory() -> Result<Self> {
        Ok(Self {
            commit_lock: std::sync::Arc::new(Mutex::new(())),
            change_index: std::sync::Arc::new(Mutex::new(ChangeIndex::default())),
            active_txns: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            contract_cache: Default::default(),
            metadata_cache: Mutex::new(None),
            prepared_cache: Mutex::new(HashMap::new()),
            bound_write_cache: Mutex::new(HashMap::new()),
            unique_index: std::sync::Arc::new(database_query::local::constraints::UniqueIndex::new()),
            layout_history: std::sync::Arc::new(Mutex::new(BTreeMap::new())),
            backend: std::sync::Arc::new(Backend::Memory { state: Mutex::new(State::default()) }),
            udfs: Mutex::new(UdfSubsystem::default()),
            objects: std::sync::Arc::new(ObjectStore::open_ephemeral()),
            closed: std::sync::Arc::new(AtomicBool::new(false)),
            full_publish: std::sync::Arc::new(AtomicBool::new(false)),
        })
    }

    /// Create a session over the same durable store as this connection.
    ///
    /// Sessions share the pager, the commit coordinator and the
    /// content-addressed object store, but keep independent statement caches,
    /// UDF registry and host adapter. Servers open the database once and hand
    /// every peer its own session so concurrent clients never reopen the file.
    /// Transactions are not session state either: each [`WriteTxn`] handle owns
    /// its private buffer, so sessions never block each other's reads.
    pub fn session(&self) -> Self {
        Self {
            backend: std::sync::Arc::clone(&self.backend),
            commit_lock: std::sync::Arc::clone(&self.commit_lock),
            change_index: std::sync::Arc::clone(&self.change_index),
            active_txns: std::sync::Arc::clone(&self.active_txns),
            contract_cache: Default::default(),
            metadata_cache: Mutex::new(None),
            prepared_cache: Mutex::new(HashMap::new()),
            bound_write_cache: Mutex::new(HashMap::new()),
            unique_index: std::sync::Arc::clone(&self.unique_index),
            layout_history: std::sync::Arc::clone(&self.layout_history),
            udfs: Mutex::new(UdfSubsystem::default()),
            objects: std::sync::Arc::clone(&self.objects),
            closed: std::sync::Arc::clone(&self.closed),
            full_publish: std::sync::Arc::clone(&self.full_publish),
        }
    }

    /// Whether writes must publish through the full rebuild path.
    pub(crate) fn publishes_everything(&self) -> bool {
        self.full_publish.load(Ordering::SeqCst)
    }

    /// Force every write on this connection and its sessions through the full
    /// rebuild path.
    ///
    /// **Not part of the `@yydb/yydb` public author surface.** It exists so a
    /// conformance suite can run the same operation sequence twice and prove the
    /// incremental and full publication paths end in the same durable state.
    #[doc(hidden)]
    pub fn set_full_publish(&self, full: bool) {
        self.full_publish.store(full, Ordering::SeqCst);
    }

    /// Cumulative WAL publication counters for this database handle.
    ///
    /// **Not part of the `@yydb/yydb` public author surface.** It exists so the
    /// measurement harness can attribute write cost between frame encoding, the
    /// durability barrier and the shm mirror. Reading it never changes behavior.
    #[doc(hidden)]
    pub fn publish_stats(&self) -> Option<database_storage::local::PublishStats> {
        match self.backend.as_ref() {
            Backend::File { database, .. } => {
                let database = database.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                Some(database.publish_stats())
            }
            Backend::Memory { .. } => None,
        }
    }

    /// Serialize the current database as a checkpointed `YDPG` main-file byte image.
    pub fn main_snapshot(&self) -> Result<Vec<u8>> {
        match self.backend.as_ref() {
            Backend::Memory { .. } => {
                let state = self.read_state()?;
                snapshot_to_main_bytes(&snapshot::snapshot_from_state(&state)?, in_memory_database_id(), 0x01)
            }
            Backend::File { path, .. } => {
                self.checkpoint()?;
                Ok(std::fs::read(path)?)
            }
        }
    }

    /// Replace the in-memory database from a `YDPG` main-file byte image.
    pub fn load_main_snapshot(&self, bytes: &[u8]) -> Result<()> {
        match self.backend.as_ref() {
            Backend::Memory { .. } => {
                let snapshot = snapshot_from_main_bytes(bytes)?;
                let state = snapshot::state_from_snapshot(&snapshot, &self.contract_cache)?;
                // The whole record set was replaced; cached unique keys describe
                // the previous image.
                self.unique_index.invalidate_all();
                self.write_state(&state)?;
                Ok(())
            }
            Backend::File { .. } => Err(Error::Unsupported("load_main_snapshot is only supported on in-memory connections")),
        }
    }

    /// Content-addressed object store (in-process for `.yydb`; `.yydx` blob roots later).
    pub fn objects(&self) -> &ObjectStore {
        &self.objects
    }

    /// Filesystem path for file-backed connections; `None` for in-memory.
    pub fn path(&self) -> Option<&Path> {
        match self.backend.as_ref() {
            Backend::File { path, .. } => Some(path.as_path()),
            Backend::Memory { .. } => None,
        }
    }

    /// Path of the `-wal` sidecar when file-backed.
    pub fn wal_path(&self) -> Option<PathBuf> {
        self.path().map(wal_path)
    }

    /// Path of the `-shm` sidecar when file-backed.
    pub fn shm_path(&self) -> Option<PathBuf> {
        self.path().map(shm_path)
    }

    pub(crate) fn is_single_file_yydb(&self) -> bool {
        self.path().is_some_and(|path| !is_yydx_main_path(path))
    }

    /// Mark this connection and all derived sessions as closed.
    ///
    /// Subsequent `prepare_vos`, `query_prepared` and other surface methods
    /// return [`Error::SessionClosed`]. The underlying storage backend stays
    /// alive for any `Arc` clones still held.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.checkpoint_on_close();
    }

    /// Fold committed WAL frames into the main file, as SQLite does when the last
    /// connection closes.
    ///
    /// Without it the journal keeps every frame from every session and each
    /// reopen replays the whole sidecar. A failed checkpoint leaves the WAL
    /// replayable, so closing stays infallible: the data is still committed and
    /// recovery reconstructs it.
    fn checkpoint_on_close(&self) {
        let Backend::File { database, .. } = self.backend.as_ref()
        else {
            return;
        };
        use std::sync::TryLockError;
        let mut database = match database.try_lock() {
            Ok(database) => database,
            Err(TryLockError::WouldBlock) => return,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        };
        if database.has_pending_wal() {
            let _ = database.checkpoint();
        }
    }

    /// Whether this connection (or a parent it was derived from via
    /// [`Self::session`]) has been closed.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Internal pre-flight gate: returns `Err(SessionClosed)` when the
    /// connection is closed. Used by every surface method that touches
    /// prepared statements so a stale handle fails fast instead of
    /// silently operating on a half-closed store.
    pub(crate) fn guard_session_alive(&self) -> Result<()> {
        if self.is_closed() { Err(Error::SessionClosed) } else { Ok(()) }
    }
}
