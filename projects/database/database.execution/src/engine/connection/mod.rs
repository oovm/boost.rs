//! [`Connection`] open paths, storage backends, and state I/O.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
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
mod group_commit;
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

/// The default record-visibility clock: wall-clock milliseconds since epoch.
fn default_clock() -> std::sync::Arc<dyn Fn() -> u64 + Send + Sync> {
    std::sync::Arc::new(|| crate::engine::kv::lease::now_millis())
}

/// The table and primary-key text one record key names, when it is a row key.
///
/// Row keys are `ROW_PREFIX + table + "/" + pk` (the pk may itself contain
/// `/`), so the first separator splits the table. Metadata, spill-chunk and
/// embedded-object keys are not row keys and return `None`.
pub(crate) fn row_key_parts(key: &str) -> Option<(&str, &str)> {
    let rest = key.strip_prefix(database_formats::yy::row::ROW_PREFIX)?;
    let (table, pk) = rest.split_once('/')?;
    (!table.is_empty() && !pk.is_empty()).then_some((table, pk))
}

#[derive(Debug, Default, Clone)]
pub(crate) struct State {
    pub(crate) schema: Option<SchemaVersion>,
    pub(crate) identity_history: Option<schema_types::IdentityHistory>,
    pub(crate) resolved_contract: Option<std::sync::Arc<schema_types::ResolvedContract>>,
    pub(crate) records: RecordSet,
    pub(crate) unique_constraints: Vec<database_types::TableUniqueConstraint>,
    /// Layouts of earlier catalog revisions retained by a deferred migration.
    pub(crate) layout_history: BTreeMap<u32, database_formats::yy::row::RowSchemaDirectory>,
    /// True when `records` contains reserved metadata and statement windows,
    /// not the complete committed key space. Such a state is safe for planning
    /// and progressive conflict checks but must never be installed as the
    /// connection's whole-image mirror.
    pub(crate) partial_records: bool,
}

pub(crate) fn state_memory_bytes(state: &State) -> u64 {
    let records = state
        .records
        .iter()
        .map(|(key, value)| key.len() as u64 + value.len() as u64 + 64)
        .sum::<u64>();
    records.saturating_add(256)
}

/// Layered record view : a whole image, or an overlay delta over a
/// shared base map.
///
/// `Whole` pins one immutable committed record map behind an `Arc`; `Layered`
/// keeps that base plus a small change set (`None` is a tombstone). Cloning a
/// `RecordSet` copies the `Arc` and the delta only, so a transaction buffer,
/// a savepoint snapshot and a pinned read view never copy the record set, and
/// a mutation writes through the overlay instead of forking the base.
#[derive(Debug, Clone)]
pub(crate) enum RecordSet {
    Whole(std::sync::Arc<BTreeMap<String, Vec<u8>>>),
    Layered { base: std::sync::Arc<BTreeMap<String, Vec<u8>>>, delta: BTreeMap<String, Option<Vec<u8>>> },
}

impl Default for RecordSet {
    fn default() -> Self {
        Self::Whole(std::sync::Arc::new(BTreeMap::new()))
    }
}

impl RecordSet {
    pub(crate) fn whole(map: std::sync::Arc<BTreeMap<String, Vec<u8>>>) -> Self {
        Self::Whole(map)
    }

    pub(crate) fn from_map(map: BTreeMap<String, Vec<u8>>) -> Self {
        Self::Whole(std::sync::Arc::new(map))
    }

    pub(crate) fn layered(base: std::sync::Arc<BTreeMap<String, Vec<u8>>>, delta: BTreeMap<String, Option<Vec<u8>>>) -> Self {
        Self::Layered { base, delta }
    }

    pub(crate) fn get(&self, key: &str) -> Option<&Vec<u8>> {
        match self {
            Self::Whole(base) => base.get(key),
            Self::Layered { base, delta } => match delta.get(key) {
                Some(value) => value.as_ref(),
                None => base.get(key),
            },
        }
    }

    pub(crate) fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    pub(crate) fn insert(&mut self, key: String, value: Vec<u8>) -> Option<Vec<u8>> {
        let previous = self.get(&key).cloned();
        self.overlay_mut().insert(key, Some(value));
        previous
    }

    pub(crate) fn remove(&mut self, key: &str) -> Option<Vec<u8>> {
        let previous = self.get(key).cloned();
        self.overlay_mut().insert(key.to_owned(), None);
        previous
    }

    /// Rows in `[start, end)` in ascending key order, merging base and overlay.
    pub(crate) fn range(&self, start: &str, end: Option<&str>) -> RecordSetIter<'_> {
        let bounds = (
            std::ops::Bound::Included(start.to_owned()),
            end.map(|end| std::ops::Bound::Excluded(end.to_owned())).unwrap_or(std::ops::Bound::Unbounded),
        );
        match self {
            Self::Whole(base) => {
                let base: Box<dyn Iterator<Item = (&String, &Vec<u8>)>> =
                    Box::new(base.range(bounds).map(|(key, value)| (key, value)));
                let delta: Box<dyn Iterator<Item = (&String, &Option<Vec<u8>>)>> = Box::new(std::iter::empty());
                RecordSetIter { base: base.peekable(), delta: delta.peekable() }
            }
            Self::Layered { base, delta } => {
                let base: Box<dyn Iterator<Item = (&String, &Vec<u8>)>> =
                    Box::new(base.range(bounds.clone()).map(|(key, value)| (key, value)));
                let delta: Box<dyn Iterator<Item = (&String, &Option<Vec<u8>>)>> =
                    Box::new(delta.range(bounds).map(|(key, value)| (key, value)));
                RecordSetIter { base: base.peekable(), delta: delta.peekable() }
            }
        }
    }

    pub(crate) fn iter(&self) -> RecordSetIter<'_> {
        self.range("", None)
    }

    #[allow(dead_code)]
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Whole(base) => base.len(),
            Self::Layered { base, delta } => {
                let mut len = base.len();
                for (key, value) in delta {
                    match value {
                        Some(_) => {
                            if !base.contains_key(key) {
                                len += 1;
                            }
                        }
                        None => {
                            if base.contains_key(key) {
                                len -= 1;
                            }
                        }
                    }
                }
                len
            }
        }
    }

    #[allow(dead_code)]
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn keys(&self) -> Vec<String> {
        self.iter().map(|(key, _)| key.clone()).collect()
    }

    #[allow(dead_code)]
    pub(crate) fn values(&self) -> Vec<Vec<u8>> {
        self.iter().map(|(_, value)| value.clone()).collect()
    }

    /// Owned copy of the merged view.
    pub(crate) fn materialize(&self) -> BTreeMap<String, Vec<u8>> {
        self.iter().map(|(key, value)| (key.clone(), value.clone())).collect()
    }

    /// The shared base map behind this view.
    pub(crate) fn base_arc(&self) -> std::sync::Arc<BTreeMap<String, Vec<u8>>> {
        match self {
            Self::Whole(base) | Self::Layered { base, .. } => std::sync::Arc::clone(base),
        }
    }

    /// The whole map, when this view is not layered.
    #[allow(dead_code)]
    pub(crate) fn as_whole(&self) -> Option<&BTreeMap<String, Vec<u8>>> {
        match self {
            Self::Whole(base) => Some(base),
            Self::Layered { .. } => None,
        }
    }

    /// The staged change set, when this view is layered.
    pub(crate) fn overlay(&self) -> Option<&BTreeMap<String, Option<Vec<u8>>>> {
        match self {
            Self::Layered { delta, .. } => Some(delta),
            Self::Whole(_) => None,
        }
    }

    /// Owned copy of the staged change set (empty for a whole image).
    pub(crate) fn overlay_owned(&self) -> BTreeMap<String, Option<Vec<u8>>> {
        self.overlay().cloned().unwrap_or_default()
    }

    /// Replace the staged change set, keeping the base shared.
    pub(crate) fn set_overlay(&mut self, delta: BTreeMap<String, Option<Vec<u8>>>) {
        let base = self.base_arc();
        *self = Self::Layered { base, delta };
    }

    /// Merge rows decoded from the pinned generation into the read base.
    ///
    /// Unlike [`Self::insert`], this does not stage a write: loaded baseline
    /// rows never enter the transaction journal. Keys with a staged value,
    /// including a tombstone, keep the private overlay verdict.
    pub(crate) fn extend_base(&mut self, rows: BTreeMap<String, Vec<u8>>) {
        match self {
            Self::Whole(base) => Arc::make_mut(base).extend(rows),
            Self::Layered { base, delta } => {
                let base = Arc::make_mut(base);
                for (key, value) in rows {
                    if !delta.contains_key(&key) {
                        base.insert(key, value);
                    }
                }
            }
        }
    }

    /// Publish `changes` on top of this view: the new image keeps the base
    /// shared and folds the change set into the overlay, compacting back to a
    /// `Whole` map once the overlay reaches half the base so the overlay can
    /// never grow into a second full copy.
    pub(crate) fn published(&self, changes: BTreeMap<String, Option<Vec<u8>>>) -> Self {
        let mut delta = self.overlay_owned();
        delta.extend(changes);
        let base = self.base_arc();
        if delta.len() * 2 >= base.len() {
            let mut merged = BTreeMap::clone(&base);
            for (key, value) in &delta {
                match value {
                    Some(value) => {
                        merged.insert(key.clone(), value.clone());
                    }
                    None => {
                        merged.remove(key);
                    }
                }
            }
            return Self::whole(std::sync::Arc::new(merged));
        }
        Self::Layered { base, delta }
    }

    fn overlay_mut(&mut self) -> &mut BTreeMap<String, Option<Vec<u8>>> {
        if let Self::Whole(base) = self {
            *self = Self::Layered { base: std::sync::Arc::clone(base), delta: BTreeMap::new() };
        }
        match self {
            Self::Whole(_) => unreachable!(),
            Self::Layered { delta, .. } => delta,
        }
    }
}

/// Empty record map used to build a borrowed `ReadRows` over an overlay.
static NO_RECORDS: BTreeMap<String, Vec<u8>> = BTreeMap::new();

/// Merged ascending iterator over a [`RecordSet`] range.
pub(crate) struct RecordSetIter<'a> {
    base: std::iter::Peekable<Box<dyn Iterator<Item = (&'a String, &'a Vec<u8>)> + 'a>>,
    delta: std::iter::Peekable<Box<dyn Iterator<Item = (&'a String, &'a Option<Vec<u8>>)> + 'a>>,
}

impl<'a> Iterator for RecordSetIter<'a> {
    type Item = (&'a String, &'a Vec<u8>);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let order = match (self.base.peek(), self.delta.peek()) {
                (Some((base_key, _)), Some((delta_key, _))) => Some(base_key.cmp(delta_key)),
                (Some(_), None) => Some(std::cmp::Ordering::Less),
                (None, Some(_)) => Some(std::cmp::Ordering::Greater),
                (None, None) => return None,
            };
            match order {
                Some(std::cmp::Ordering::Less) => return self.base.next(),
                Some(std::cmp::Ordering::Equal) => {
                    let (key, _) = self.base.next().expect("peeked");
                    let (_, value) = self.delta.next().expect("peeked");
                    if let Some(value) = value {
                        return Some((key, value));
                    }
                }
                Some(std::cmp::Ordering::Greater) => {
                    let (key, value) = self.delta.next().expect("peeked");
                    if let Some(value) = value {
                        return Some((key, value));
                    }
                }
                _ => return None,
            }
        }
    }
}

impl<'a> std::iter::IntoIterator for &'a RecordSet {
    type Item = (&'a String, &'a Vec<u8>);
    type IntoIter = RecordSetIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Row source over a layered record view: the executor scans merged rows
/// without the view ever materializing.
impl database_storage::local::RowSource for RecordSet {
    fn rows_with_prefix<'a>(&'a self, prefix: &str) -> Box<dyn Iterator<Item = Result<database_storage::local::snapshot::RowRecord<'a>>> + 'a> {
        let end = Connection::prefix_upper_bound(prefix);
        Box::new(self.range(prefix, end.as_deref()).map(|(key, value)| Ok(database_storage::local::snapshot::RowRecord { key, bytes: value })))
    }
}

/// The record-map view the statement executor runs against: either an owned
/// whole map (the external `local` surface) or an engine [`RecordSet`].
pub(crate) trait RecordStore {
    fn get(&self, key: &str) -> Option<&Vec<u8>>;
    fn insert(&mut self, key: String, value: Vec<u8>) -> Option<Vec<u8>>;
    fn remove(&mut self, key: &str) -> Option<Vec<u8>>;
    /// Every key in the view, ascending.
    fn keys(&self) -> Vec<String>;
    /// Rows stored under `table`, ascending, owned copies.
    fn table_entries(&self, table: &str) -> Vec<(String, Vec<u8>)>;
    /// Owned prefix-scoped copy of `table`'s rows for the shared constraint
    /// helpers, which only ever look at one table.
    fn table_map(&self, table: &str) -> BTreeMap<String, Vec<u8>>;
    /// The storage row view the operator pipeline scans.
    fn read_rows(&self) -> database_storage::local::ReadRows<'_>;
}

impl RecordStore for BTreeMap<String, Vec<u8>> {
    fn get(&self, key: &str) -> Option<&Vec<u8>> {
        BTreeMap::get(self, key)
    }

    fn insert(&mut self, key: String, value: Vec<u8>) -> Option<Vec<u8>> {
        BTreeMap::insert(self, key, value)
    }

    fn remove(&mut self, key: &str) -> Option<Vec<u8>> {
        BTreeMap::remove(self, key)
    }

    fn keys(&self) -> Vec<String> {
        self.keys().cloned().collect()
    }

    fn table_entries(&self, table: &str) -> Vec<(String, Vec<u8>)> {
        let prefix = database_formats::yy::row::table_prefix(table);
        self.range(prefix.clone()..)
            .take_while(|(key, _)| key.starts_with(&prefix))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }

    fn table_map(&self, table: &str) -> BTreeMap<String, Vec<u8>> {
        self.table_entries(table).into_iter().collect()
    }

    fn read_rows(&self) -> database_storage::local::ReadRows<'_> {
        database_storage::local::ReadRows::owned(self)
    }
}

impl RecordStore for RecordSet {
    fn get(&self, key: &str) -> Option<&Vec<u8>> {
        RecordSet::get(self, key)
    }

    fn insert(&mut self, key: String, value: Vec<u8>) -> Option<Vec<u8>> {
        RecordSet::insert(self, key, value)
    }

    fn remove(&mut self, key: &str) -> Option<Vec<u8>> {
        RecordSet::remove(self, key)
    }

    fn keys(&self) -> Vec<String> {
        RecordSet::keys(self)
    }

    fn table_entries(&self, table: &str) -> Vec<(String, Vec<u8>)> {
        let prefix = database_formats::yy::row::table_prefix(table);
        self.range(&prefix, None)
            .take_while(|(key, _)| key.starts_with(&prefix))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }

    fn table_map(&self, table: &str) -> BTreeMap<String, Vec<u8>> {
        self.table_entries(table).into_iter().collect()
    }

    fn read_rows(&self) -> database_storage::local::ReadRows<'_> {
        match self {
            Self::Whole(base) => database_storage::local::ReadRows::owned(base),
            Self::Layered { .. } => database_storage::local::ReadRows::borrowed(&NO_RECORDS, self),
        }
    }
}

/// Record keys one open transaction wrote, the dependencies it observed, and
/// whether its change set is exact.
///
/// Every statement that can name the record windows it reaches contributes the
/// keys it held before and after running, together with the bytes the
/// transaction snapshot held for them the first time they were touched.
/// Commit diffs the final transaction state against that first pre-image, so
/// publishing never has to read the durable image for those keys again. A
/// transaction marks itself `wholesale` only when its change set cannot be
/// expressed by keys at all: a metadata or DDL change, or a statement whose
/// reachable windows cannot be proven. Record-level writes — including a
/// savepoint restore, which rewinds the overlay in place — always publish a
/// delta.
///
/// Beyond the write set, the journal carries the serializable dependency
/// record : point-read keys whose durable value must not have moved,
/// and the logical ranges narrowed reads actually observed, validated against
/// the coordinator's [`ChangeIndex`] at commit time. A savepoint restore keeps
/// these dependencies: undoing a write never undoes the fact that the
/// transaction read what it read.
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
/// The buffer pins the committed image the transaction started from (`base`)
/// and works on an overlay of it (`state`): a begin costs one `Arc` clone, and
/// every staged write lands in the record overlay plus the journal .
/// It is reachable only through the owning [`WriteTxn`] handle, so a staged
/// transaction can never leak into another session's reads.
#[derive(Debug)]
pub(crate) struct TxnBuffer {
    /// The committed image pinned at begin; reads inside the transaction see
    /// it plus the overlay, and commit validates against the latest image.
    pub(crate) base: std::sync::Arc<State>,
    /// File-backed generation pinned for this transaction. `None` for the
    /// in-memory backend, whose base already shares the complete record map.
    pub(crate) pages: Option<std::sync::Arc<database_storage::local::PageView>>,
    /// Embedded object keys already present at the pinned generation. Window
    /// decoding records them so commit preparation never mistakes a loaded
    /// baseline object for a newly staged object.
    pub(crate) loaded_objects: BTreeSet<String>,
    pub(crate) state: State,
    pub(crate) journal: TxnJournal,
    /// Named savepoint snapshots, innermost last. A snapshot is the staged
    /// overlay plus the metadata fields, so taking or restoring one copies no
    /// record map.
    pub(crate) savepoints: Vec<(String, Savepoint)>,
    pub(crate) base_sequence: u64,
    /// The record-visibility instant pinned at begin . Every expiry
    /// verdict inside the transaction — reads, staged pre-images, and commit
    /// validation — uses this value, never a live wall reading, so a record
    /// that is visible at begin stays visible to the commit and one that is
    /// expired at begin stays invisible throughout.
    pub(crate) snapshot_now: u64,
    /// Set when the transaction itself staged a metadata change . A
    /// buffer that did not publish the *current* root metadata with its delta
    /// instead of its base's, so an unrelated DDL commit is never rewound by a
    /// later delta publish; a buffer that did publishes its own.
    pub(crate) metadata_dirty: bool,
}

impl TxnBuffer {
    /// The empty buffer a committed handle is left holding: its real buffer
    /// moved to the group-commit coordinator, so the drop path must not
    /// release the active-transaction slot a second time.
    pub(crate) fn empty() -> Self {
        Self {
            base: std::sync::Arc::new(State::default()),
            pages: None,
            loaded_objects: BTreeSet::new(),
            state: State::default(),
            journal: TxnJournal::default(),
            savepoints: Vec::new(),
            base_sequence: 0,
            snapshot_now: 0,
            metadata_dirty: false,
        }
    }
}

/// One savepoint's private snapshot .
///
/// The overlay holds only staged keys, so a savepoint is cheap. Restoring it
/// re-applies exactly what the later writes moved; the journal keeps its
/// observed keys and ranges because a rolled-back read dependency must stay
/// recorded even after its write is undone.
#[derive(Debug, Clone)]
pub(crate) struct Savepoint {
    pub(crate) overlay: BTreeMap<String, Option<Vec<u8>>>,
    pub(crate) schema: Option<SchemaVersion>,
    pub(crate) identity_history: Option<schema_types::IdentityHistory>,
    pub(crate) resolved_contract: Option<std::sync::Arc<schema_types::ResolvedContract>>,
    pub(crate) unique_constraints: Vec<database_types::TableUniqueConstraint>,
    pub(crate) layout_history: BTreeMap<u32, database_formats::yy::row::RowSchemaDirectory>,
}

/// An explicit write transaction owned by its handle .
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

/// Where a pinned read view reads its rows from .
///
/// The memory backend already holds every row in the committed mirror, so a
/// view pins that image directly. The file backend pins a storage page view
/// instead: the reserved metadata decoded at the pinned generation plus the
/// page-number version index the pager retains while the handle lives. Rows
/// then reach statements as bounded windows through the handle, so opening a
/// view and running queries through it never materializes the whole image.
pub(crate) enum ViewSource {
    /// The whole committed image pinned at open (memory backend).
    Mirror(std::sync::Arc<State>),
    /// A pinned page-view generation plus its metadata (file backend).
    Pages { view: std::sync::Arc<database_storage::local::PageView>, metadata: std::sync::Arc<State> },
}

/// A committed read view pinned to one database version .
///
/// Created by [`Connection::read_view`]. The view is bound to one committed
/// generation: every read through the handle runs against that pinned image,
/// so later commits are invisible to it and a long-lived view sees stable
/// values. [`Self::sequence`] reports the commit version the view was taken
/// at, which is the identity a host caches results under so a late stale
/// response can never overwrite a newer cached version.
///
/// Physical invariant (storage wrap-up audit, page-view
/// migration): a file-backed view reads whole logical values through its page
/// handle — spilled records are reassembled from the chunk rows of the pinned
/// generation, so a fold or checkpoint that moved pages never surfaces a
/// header or a truncation. The only post-pin disk path beyond the pinned
/// generation's pages is the content-addressed blob tree of a `.yydx` object
/// store: blob files are immutable and keyed by content hash, and WAL folding
/// or page reuse never writes to that directory. The assertion tests live in
/// [`super::state`] and `tests/engine/pinned_view.rs`.
pub struct ReadView {
    pub(crate) conn: Connection,
    pub(crate) sequence: u64,
    /// The pinned image or page-view generation the handle reads through.
    pub(crate) source: ViewSource,
    /// The record-visibility instant pinned with the image : a record
    /// that is live when the view opens stays live for every read through the
    /// view, however far the wall clock moves, and one that is expired at open
    /// never becomes visible. The view's content is byte-stable across time.
    pub(crate) now: u64,
}

/// Runtime conflict index of the commit coordinator .
///
/// Every publish records the keys it changed together with the commit sequence
/// that carried them. Point reads, missing keys, CAS and write keys validate
/// "did this key change after my base" against the same per-key sequence a
/// range walk consults, so one versioned domain answers every dependency shape
/// and bytes never decide a conflict. A catalog (DDL) publish names the tables
/// whose stored shape or rules it moved in `catalog`: a transaction conflicts
/// only when its journal touches one of those tables, so an unrelated DDL
/// commits in parallel with open delta transactions . A publish that
/// cannot name its changed keys or tables at all (a whole-image rebuild) raises
/// `wholesale_upto` instead: every range observed before that sequence is then
/// conservatively treated as changed.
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
    /// Table → last catalog publish sequence that changed that table's stored
    /// shape, row-key name or rules .
    pub(crate) catalog: BTreeMap<String, u64>,
}

impl ChangeIndex {
    /// Record that `keys` changed at `sequence`.
    pub(crate) fn record(&mut self, keys: impl IntoIterator<Item = String>, sequence: u64) {
        for key in keys {
            self.last.insert(key, sequence);
        }
    }

    /// Record that the catalog of `tables` changed at `sequence`.
    pub(crate) fn record_catalog(&mut self, tables: impl IntoIterator<Item = String>, sequence: u64) {
        for table in tables {
            self.catalog.insert(table, sequence);
        }
    }

    /// Fold the whole image into `sequence`: no range stays provably unchanged.
    pub(crate) fn wholesale(&mut self, sequence: u64) {
        self.last.clear();
        self.catalog.clear();
        self.wholesale_upto = sequence;
    }

    /// Whether `key` changed at a sequence newer than `base`.
    ///
    /// The point-key arm of the same versioned conflict domain ranges consult:
    /// `A → B → A` and `absent → inserted → deleted` both leave the bytes equal
    /// to the transaction's base, but the key's last-change sequence moved, so
    /// the dependency is real and must conflict .
    pub(crate) fn changed_after(&self, key: &str, base: u64) -> bool {
        self.last.get(key).is_some_and(|sequence| *sequence > base)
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

/// One committed snapshot pinned by live handles, with the holders counted by
/// kind (storage wrap-up, page-view migration).
///
/// A sequence identifies exactly one committed image, so views and
/// transactions that pin the same version share one entry. The entry lives as
/// long as any handle does: readers are pinned [`ReadView`]s, writers are
/// open [`WriteTxn`] bases. A file-backed read view carries no whole-image
/// mirror — its `image` is metadata-only and its `page_view` names the pinned
/// storage generation. Reclaim walks the image mirrors and the pinned
/// generations to keep every blob a live snapshot can still resolve.
pub(crate) struct SnapshotPin {
    pub(crate) image: std::sync::Arc<State>,
    /// The storage page view a file-backed read view pins . Its
    /// generation is the live snapshot when the mirror image is metadata-only:
    /// reclaim resolves that generation's rows through the handle, so a blob
    /// only the pinned pages reference survives the sweep.
    pub(crate) page_view: Option<std::sync::Arc<database_storage::local::PageView>>,
    pub(crate) readers: usize,
    pub(crate) writers: usize,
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
/// # Concurrency model 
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
    /// only writes that publish durable state do. The group-commit leader
    /// holds it across the whole collect-validate-barrier-publish pipeline so
    /// non-transaction publishes (DDL, leases, raw KV) serialize with groups.
    pub(crate) commit_lock: std::sync::Arc<Mutex<()>>,
    /// Group-commit coordinator : the bounded queue of transactions
    /// waiting for their barrier, and the leader that runs it.
    pub(crate) group_commit: std::sync::Arc<group_commit::CommitCoordinator>,
    /// The leader's per-round group cap, shared by sessions so a host can tune
    /// the latency/throughput trade-off without a rebuild. The default is the
    /// benchmarked `group_commit::MAX_GROUP`.
    pub(crate) group_commit_limit: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Runtime conflict index maintained by the commit coordinator.
    pub(crate) change_index: std::sync::Arc<Mutex<ChangeIndex>>,
    /// Live write transactions on this database. The change index may only be
    /// pruned while this is zero, because an open transaction still validates
    /// against it.
    pub(crate) active_txns: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Long-read observability and compaction safety : live pinned
    /// views keyed by their commit sequence, each entry carrying the image the
    /// handles pin. The count and the oldest sequence let a host see how far
    /// the WAL could be held back by long readers; the image makes the same
    /// registry the authority for the orphan-GC reference closure, so a live
    /// snapshot's blobs are never reclaimed under it (storage wrap-up).
    /// Write transactions pin their base image here too, as writers.
    pub(crate) read_views: std::sync::Arc<Mutex<BTreeMap<u64, SnapshotPin>>>,
    pub(crate) read_view_total: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Maximum commit-sequence distance a live read view may sit behind the
    /// head before its next access is terminated with an explicit error
    /// (0 = unlimited,). The budget no longer folds the WAL: pinned
    /// readers stay correct through the storage page view's version index, and
    /// physical growth is bounded by the WAL byte budget and view retention.
    pub(crate) read_view_budget: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// The database's clock: milliseconds since UNIX epoch, shared by sessions.
    ///
    /// Record visibility never reads the wall clock directly : a root
    /// operation takes this clock at its own instant (that instant *is* its
    /// snapshot), while a [`ReadView`] and a [`WriteTxn`] pin it once at open
    /// and answer every expiry verdict from the pinned value, so a snapshot's
    /// content is stable across wall time. A host (or a test) may replace the
    /// source through [`Connection::set_clock_for_test`]; leases are exempt and
    /// always read the live system clock ([`crate::engine::kv::lease`]).
    pub(crate) clock: std::sync::Arc<Mutex<std::sync::Arc<dyn Fn() -> u64 + Send + Sync>>>,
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
    /// Pinned image of the latest committed state .
    ///
    /// Every publish path installs the new image here under `commit_lock`, so
    /// reads serve from this mirror instead of decoding the durable image on
    /// every statement. A point that changes storage outside a publish path
    /// (the WAL checkpoint counter) clears the mirror instead. Reads clone the
    /// `Arc` in a short critical section and decode outside the lock.
    pub(crate) root: std::sync::Arc<Mutex<Option<std::sync::Arc<State>>>>,
    /// Per-database memory budget in bytes, shared by every session of this
    /// handle. Zero means unlimited. File-backed connections mirror this limit
    /// into the pager; memory-backed connections enforce it on state publishes.
    pub(crate) memory_budget: std::sync::Arc<AtomicU64>,
}

impl Connection {
    /// Open (or create) a database at `path` with delete journal mode.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_flags(path, OpenFlags::new())
    }

    /// Open (or create) a `.yydx` main file with sibling `<stem>-objects/` blob root.
    ///
    /// This is the formal `.yydx` entry, so it opens in WAL mode :
    /// every commit appends its own `YYWL` transaction frame and crosses one
    /// durability barrier, and a delete-mode main-file rewrite never becomes
    /// the normal path. An existing delete-mode main file opens as-is — the
    /// pager creates the sidecar and keeps reading the same page image — so the
    /// switch rewrites no business data.
    pub fn open_yydx(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if path.extension().and_then(|ext| ext.to_str()) != Some("yydx") {
            return Err(Error::Unsupported("open_yydx requires a .yydx main file path"));
        }
        Self::open_with_flags(path, OpenFlags::wal())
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
            group_commit: std::sync::Arc::new(group_commit::CommitCoordinator::default()),
            group_commit_limit: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(group_commit::MAX_GROUP)),
            change_index: std::sync::Arc::new(Mutex::new(ChangeIndex::default())),
            active_txns: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            read_views: std::sync::Arc::new(Mutex::new(BTreeMap::new())),
            read_view_total: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            read_view_budget: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            clock: std::sync::Arc::new(Mutex::new(default_clock())),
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
            root: std::sync::Arc::new(Mutex::new(None)),
            memory_budget: std::sync::Arc::new(AtomicU64::new(0)),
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
            group_commit: std::sync::Arc::new(group_commit::CommitCoordinator::default()),
            group_commit_limit: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(group_commit::MAX_GROUP)),
            change_index: std::sync::Arc::new(Mutex::new(ChangeIndex::default())),
            active_txns: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            read_views: std::sync::Arc::new(Mutex::new(BTreeMap::new())),
            read_view_total: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            read_view_budget: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            clock: std::sync::Arc::new(Mutex::new(default_clock())),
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
            root: std::sync::Arc::new(Mutex::new(None)),
            memory_budget: std::sync::Arc::new(AtomicU64::new(0)),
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
            group_commit: std::sync::Arc::clone(&self.group_commit),
            group_commit_limit: std::sync::Arc::clone(&self.group_commit_limit),
            change_index: std::sync::Arc::clone(&self.change_index),
            active_txns: std::sync::Arc::clone(&self.active_txns),
            read_views: std::sync::Arc::clone(&self.read_views),
            read_view_total: std::sync::Arc::clone(&self.read_view_total),
            read_view_budget: std::sync::Arc::clone(&self.read_view_budget),
            clock: std::sync::Arc::clone(&self.clock),
            contract_cache: Default::default(),
            metadata_cache: Mutex::new(None),
            prepared_cache: Mutex::new(HashMap::new()),
            bound_write_cache: Mutex::new(HashMap::new()),
            unique_index: std::sync::Arc::clone(&self.unique_index),
            layout_history: std::sync::Arc::clone(&self.layout_history),
            udfs: Mutex::new(UdfSubsystem::default()),
            objects: std::sync::Arc::clone(&self.objects),
            closed: std::sync::Arc::clone(&self.closed),
            root: std::sync::Arc::clone(&self.root),
            memory_budget: std::sync::Arc::clone(&self.memory_budget),
        }
    }

    /// Set the group-commit leader's per-round group cap .
    ///
    /// The cap trades single-commit latency for batched throughput: a round
    /// drains at most this many queued transactions under one durability
    /// barrier. Values are clamped to `1..=MAX_QUEUE`; the default is the
    /// benchmarked [`group_commit::MAX_GROUP`].
    pub fn set_group_commit_limit(&self, limit: usize) {
        self.group_commit_limit.store(limit.clamp(1, group_commit::MAX_QUEUE), Ordering::Relaxed);
    }

    /// The current group-commit per-round cap.
    pub fn group_commit_limit(&self) -> usize {
        self.group_commit_limit.load(Ordering::Relaxed)
    }

    /// The pinned committed image, when the mirror is warm.
    pub(crate) fn pinned_image(&self) -> Option<std::sync::Arc<State>> {
        self.root.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    /// The current committed image: the mirror when warm, else a full decode
    /// that also refills the mirror. A configured memory budget keeps the
    /// mirror cold so the full image is not duplicated in memory.
    pub(crate) fn current_image(&self) -> Result<std::sync::Arc<State>> {
        if let Some(image) = self.pinned_image() {
            return Ok(image);
        }
        let state = self.read_state()?;
        let image = std::sync::Arc::new(state);
        if !self.memory_budget_limited() {
            let mut root = self.root.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if root.is_none() {
                *root = Some(std::sync::Arc::clone(&image));
            }
        }
        Ok(image)
    }

    /// Install a freshly published image as the committed mirror. Under a
    /// memory budget the whole-image mirror stays cold.
    fn install_root(&self, image: std::sync::Arc<State>) {
        if self.memory_budget_limited() {
            self.invalidate_root();
            return;
        }
        *self.root.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(image);
    }

    /// Whether a non-zero memory budget is configured for this database.
    pub(crate) fn memory_budget_limited(&self) -> bool {
        self.memory_budget.load(Ordering::Relaxed) != 0
    }

    /// Drop the mirror after a storage change that bypassed a publish path.
    pub(crate) fn invalidate_root(&self) {
        *self.root.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    /// Whether the committed image mirror is warm .
    ///
    /// **Measurement surface only.** A cold mirror proves no read has
    /// materialized the whole durable image; a file-backed [`ReadView`] must
    /// never warm it just by being opened or queried.
    #[doc(hidden)]
    pub fn is_mirror_warm(&self) -> bool {
        self.pinned_image().is_some()
    }

    /// Bytes the storage pager retains for live page views (long-read
    /// memory bound). `None` for in-memory connections.
    #[doc(hidden)]
    pub fn storage_version_bytes(&self) -> Option<usize> {
        match self.backend.as_ref() {
            Backend::File { database, .. } => Some(database.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).version_bytes()),
            Backend::Memory { .. } => None,
        }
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

    /// Set the storage WAL byte budget: a confirmed commit whose uncheckpointed
    /// WAL exceeds it folds the journal synchronously (WAL growth
    /// budget). Memory-backed connections have no journal and ignore it.
    pub fn set_wal_budget(&self, bytes: u64) {
        if let Backend::File { database, .. } = self.backend.as_ref() {
            database.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).set_wal_budget(bytes);
        }
    }

    /// Set the database working-set memory budget in bytes; zero disables it.
    ///
    /// For file-backed databases this bounds the pager's resident page images,
    /// lazy read cache, decoded-page cache, live-view versions, and storage
    /// query windows/scans; the full-image mirror also stays cold while a
    /// budget is active. For in-memory databases it caps the logical state
    /// size. A failed publish reports [`Error::MemoryBudgetExceeded`] and
    /// leaves the previously committed image intact.
    pub fn set_memory_budget(&self, bytes: u64) -> Result<()> {
        match self.backend.as_ref() {
            Backend::File { database, .. } => {
                database.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).set_memory_budget(bytes)?;
                self.memory_budget.store(bytes, Ordering::SeqCst);
                if bytes > 0 {
                    self.invalidate_root();
                }
                Ok(())
            }
            Backend::Memory { state } => {
                if bytes > 0 {
                    let state = state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    let used = state_memory_bytes(&state);
                    if used > bytes {
                        return Err(Error::MemoryBudgetExceeded {
                            limit_bytes: bytes,
                            used_bytes: used,
                            requested_bytes: used.saturating_sub(bytes),
                        });
                    }
                }
                self.memory_budget.store(bytes, Ordering::SeqCst);
                if bytes > 0 {
                    self.invalidate_root();
                }
                Ok(())
            }
        }
    }

    /// Configured working-set memory budget in bytes, or `None` when unlimited.
    pub fn memory_budget(&self) -> Option<u64> {
        match self.memory_budget.load(Ordering::SeqCst) {
            0 => None,
            bytes => Some(bytes),
        }
    }

    /// Bytes currently retained by the pager working set (file-backed) or the
    /// logical state image (in-memory).
    pub fn memory_usage_bytes(&self) -> u64 {
        match self.backend.as_ref() {
            Backend::File { database, .. } => database.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).memory_usage(),
            Backend::Memory { state } => state_memory_bytes(&state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())),
        }
    }

    /// Refuse a memory-backed publish whose whole state would exceed the budget.
    pub(crate) fn ensure_state_fits_memory_budget(&self, previous_bytes: u64, state: &State) -> Result<()> {
        let limit = self.memory_budget.load(Ordering::Relaxed);
        if limit == 0 {
            return Ok(());
        }
        let required = state_memory_bytes(state);
        if required <= limit {
            return Ok(());
        }
        Err(Error::MemoryBudgetExceeded {
            limit_bytes: limit,
            used_bytes: previous_bytes,
            requested_bytes: required.saturating_sub(previous_bytes),
        })
    }

    /// Number of live pinned read views on this database .
    pub fn read_view_count(&self) -> usize {
        self.read_view_total.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Commit sequence of the oldest live pinned read view, when any exists.
    /// A long gap between this and the latest commit sequence is how a host
    /// sees a long read holding the WAL fold point back; the alert/reject
    /// policy past a budget is a later batch (keeps cancellation with
    /// the caller).
    pub fn oldest_read_sequence(&self) -> Option<u64> {
        self.read_views
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .find(|(_, pin)| pin.readers > 0)
            .map(|(sequence, _)| *sequence)
    }

    pub(crate) fn register_read_view(&self, sequence: u64, image: std::sync::Arc<State>) {
        let mut views = self.read_views.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let pin = views.entry(sequence).or_insert_with(|| SnapshotPin { image, page_view: None, readers: 0, writers: 0 });
        pin.readers += 1;
        self.read_view_total.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// Register a file-backed read view: its image entry is metadata-only and
    /// the live snapshot authority is the pinned page-view generation
    /// . A second view at the same sequence pins the same content, so
    /// the entry's handle keeps describing that generation.
    pub(crate) fn register_read_view_pages(&self, sequence: u64, metadata: std::sync::Arc<State>, view: std::sync::Arc<database_storage::local::PageView>) {
        let mut views = self.read_views.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let pin = views.entry(sequence).or_insert_with(|| SnapshotPin { image: metadata, page_view: Some(view), readers: 0, writers: 0 });
        pin.readers += 1;
        self.read_view_total.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    pub(crate) fn unregister_read_view(&self, sequence: u64) {
        let mut views = self.read_views.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(pin) = views.get_mut(&sequence) {
            pin.readers = pin.readers.saturating_sub(1);
            if pin.readers == 0 && pin.writers == 0 {
                views.remove(&sequence);
            }
        }
        self.read_view_total.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// Pin the base image of an open write transaction (storage wrap-up).
    ///
    /// A transaction reads through its pinned base, so a blob the base
    /// references must survive compaction for as long as the handle is open.
    /// The release points mirror the active-transaction counter exactly:
    /// commit (after the coordinator's receipt), rollback, and the drop path.
    pub(crate) fn register_txn_base(&self, sequence: u64, image: std::sync::Arc<State>) {
        let mut views = self.read_views.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let pin = views.entry(sequence).or_insert_with(|| SnapshotPin { image, page_view: None, readers: 0, writers: 0 });
        pin.writers += 1;
    }

    /// Register a page-backed write transaction with the same retention rules
    /// as a pinned read view.
    pub(crate) fn register_txn_base_pages(
        &self,
        sequence: u64,
        metadata: std::sync::Arc<State>,
        view: std::sync::Arc<database_storage::local::PageView>,
    ) {
        let mut views = self.read_views.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let pin = views.entry(sequence).or_insert_with(|| SnapshotPin { image: metadata, page_view: Some(view), readers: 0, writers: 0 });
        pin.writers += 1;
    }

    /// Release one transaction's pin on the base image.
    pub(crate) fn release_txn_base(&self, sequence: u64) {
        let mut views = self.read_views.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(pin) = views.get_mut(&sequence) {
            pin.writers = pin.writers.saturating_sub(1);
            if pin.readers == 0 && pin.writers == 0 {
                views.remove(&sequence);
            }
        }
    }

    /// Every committed snapshot a live handle pins, atomically (storage
    /// wrap-up, page-view migration).
    ///
    /// This is the snapshot-union read surface of the existing registry: one
    /// lock acquisition returns clones of all pinned images (and the page-view
    /// generations behind metadata-only file views), so a reclaim that holds
    /// the publish lock cannot interleave a pin it does not see. A handle
    /// created after the union was taken pins the current root — the image the
    /// same scan already covered — never an older one.
    pub(crate) fn live_snapshot_pins(&self) -> Vec<(std::sync::Arc<State>, Option<std::sync::Arc<database_storage::local::PageView>>)> {
        self.read_views
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .map(|pin| (std::sync::Arc::clone(&pin.image), pin.page_view.as_ref().map(std::sync::Arc::clone)))
            .collect()
    }

    /// Cap how far a live read view may hold the commit head back .
    ///
    /// `None` (the default) leaves long reads observable but unbounded. Once
    /// set, a transaction commit whose oldest live view sits further than
    /// `max_distance` sequences behind the head folds the WAL past that view
    /// instead of letting the journal grow with it. The fold is safe for the
    /// view: reads serve the pinned in-memory mirror, and a fold only moves
    /// already-durable WAL frames into the main file for crash recovery — a
    /// view never re-reads a folded frame.
    pub fn set_read_view_budget(&self, max_distance: Option<u64>) {
        self.read_view_budget.store(max_distance.unwrap_or(0), std::sync::atomic::Ordering::SeqCst);
    }

    /// The configured read-view distance budget, `None` when unlimited.
    pub fn read_view_budget(&self) -> Option<u64> {
        match self.read_view_budget.load(std::sync::atomic::Ordering::SeqCst) {
            0 => None,
            distance => Some(distance),
        }
    }

    /// Whether one pinned read view has fallen past the configured long-read
    /// budget . An expired view terminates its next access with an
    /// explicit error instead of silently re-pinning the new head.
    pub(crate) fn read_view_expired(&self, sequence: u64) -> bool {
        let budget = self.read_view_budget.load(std::sync::atomic::Ordering::SeqCst);
        if budget == 0 {
            return false;
        }
        let head = self
            .pinned_image()
            .map(|image| crate::engine::kv::lease::read_u64_meta(&image.records, crate::engine::kv::lease::META_COMMIT_SEQ))
            .unwrap_or(0);
        head.saturating_sub(sequence) > budget
    }

    /// Lifetime probe counters of the shared unique-key cache. Measurement
    /// surface only: reading them never changes frames, ordering or durability.
    #[doc(hidden)]
    pub fn unique_index_stats(&self) -> database_query::local::constraints::UniqueIndexStats {
        self.unique_index.stats()
    }

    /// The database's record-visibility clock, in milliseconds since epoch.
    ///
    /// Root operations call this at their own instant; a [`ReadView`] and a
    /// [`WriteTxn`] pin it once at open and never read the wall clock again, so
    /// expiry verdicts are snapshot-stable . Leases are exempt and read
    /// the live system clock.
    pub(crate) fn now(&self) -> u64 {
        (self.clock.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))()
    }

    /// Replace the record-visibility clock. Measurement harness only: a test
    /// installs a deterministic source and advances it explicitly, removing any
    /// dependence on sleep margins. Sessions of this database share the source;
    /// snapshots already pinned keep their pinned instant.
    #[doc(hidden)]
    pub fn set_clock_for_test(&self, clock: impl Fn() -> u64 + Send + Sync + 'static) {
        *self.clock.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = std::sync::Arc::new(clock);
    }

    /// Whether the storage handle is frozen on an unconfirmed commit outcome.
    /// A frozen handle rejects writes with [`Error::CommitUnconfirmed`] until
    /// [`Connection::recover_storage`] runs .
    pub fn is_storage_frozen(&self) -> bool {
        match self.backend.as_ref() {
            Backend::File { database, .. } => database.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).is_frozen(),
            Backend::Memory { .. } => false,
        }
    }

    /// Re-establish the durable committed prefix after an unconfirmed outcome
    /// and lift the write guard.
    pub fn recover_storage(&self) -> Result<()> {
        match self.backend.as_ref() {
            Backend::File { database, .. } => database.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).recover().map(|_| ()),
            Backend::Memory { .. } => Ok(()),
        }
    }

    /// Fail the next `count` commit durability barriers. Measurement harness
    /// only; it models the fsync that fails after the frames were handed to
    /// the journal.
    #[doc(hidden)]
    pub fn test_fail_next_publish_syncs(&self, count: usize) {
        if let Backend::File { database, .. } = self.backend.as_ref() {
            database.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).test_fail_next_wal_syncs(count);
        }
    }

    /// Delay every commit durability barrier by `ms`. Measurement harness
    /// only; it keeps the group leader parked inside the barrier so a caller
    /// can observe the grouped window.
    #[doc(hidden)]
    pub fn test_set_publish_sync_delay(&self, ms: u64) {
        if let Backend::File { database, .. } = self.backend.as_ref() {
            database.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).test_set_wal_sync_delay(ms);
        }
    }

    /// The path a rejected or unconfirmed write names in its error.
    pub(crate) fn busy_path(&self) -> String {
        self.path().map(|path| path.display().to_string()).unwrap_or_else(|| "memory".to_owned())
    }

    /// Release one active-transaction slot without publishing (the group
    /// coordinator calls this for every member it delivered, and for a
    /// rejected arrival).
    pub(crate) fn finish_committed_txn(&self) {
        self.finish_committed_txns(1);
    }

    fn finish_committed_txns(&self, count: usize) {
        for _ in 0..count {
            self.active_txns.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
        if self.active_txns.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            let mut changes = self.change_index.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            changes.last.clear();
            changes.catalog.clear();
        }
    }

    /// Stable identity of the durable database image .
    ///
    /// A file-backed database reports the id the storage pager cached from the
    /// validated page-0 header at open time. An in-memory database reports the
    /// engine's fixed in-memory id.
    pub fn database_id(&self) -> Result<[u8; 16]> {
        match self.backend.as_ref() {
            Backend::File { database, .. } => {
                Ok(database.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).database_id())
            }
            Backend::Memory { .. } => Ok(in_memory_database_id()),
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
                // the previous image and no narrower change set can be named.
                self.unique_index.invalidate_wholesale();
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
