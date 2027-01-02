use std::collections::{BTreeMap, BTreeSet};

use crate::engine::{
    Error, Result,
    journal::JournalMode,
    kv::{lease, retention as ttl},
    objects::EMBEDDED_OBJECT_PREFIX,
    storage::{snapshot, spill},
};
use database_storage::local::{PageView, snapshot::RecordWindow};

use super::{Backend, Connection, RecordSet, State, TxnBuffer, is_yydx_main_path};

/// Window covering the chunk rows of oversized values.
///
/// Every read that decodes rows needs those chunks to rebuild the values they
/// belong to, so the window travels with the statement window rather than
/// forcing a full record-tree scan.
fn spill_window() -> RecordWindow {
    RecordWindow { start: spill::SPILL_PREFIX.to_owned(), end: Some(spill::SPILL_END.to_owned()) }
}

impl Connection {
    /// Merge one pinned-generation window into a write transaction's read base.
    ///
    /// Rows decoded from disk are not writes: they enter the shared base map,
    /// so the journal still names only keys the statement actually changes.
    /// Embedded object keys are tracked separately for commit preparation.
    pub(crate) fn load_txn_window(
        &self,
        buf: &mut TxnBuffer,
        window: Option<&database_query::local::ReadWindow>,
        observe: bool,
    ) -> Result<()> {
        let Some(view) = buf.pages.clone() else { return Ok(()) };
        let loaded = self.view_txn_window_state(&view, &buf.base, window)?;
        let mut rows = BTreeMap::new();
        for (key, value) in loaded.records.iter() {
            if key.starts_with(snapshot::META_PREFIX) {
                continue;
            }
            if key.starts_with(EMBEDDED_OBJECT_PREFIX) {
                buf.loaded_objects.insert(key.clone());
                continue;
            }
            rows.insert(key.clone(), value.clone());
            if observe && !buf.journal.keys.contains(key) {
                buf.journal.observed.insert(key.clone());
            }
        }
        buf.state.records.extend_base(rows);
        Ok(())
    }

    /// Load exact keys through the pinned page generation.
    pub(crate) fn load_txn_keys(&self, buf: &mut TxnBuffer, keys: impl IntoIterator<Item = String>, observe: bool) -> Result<()> {
        for key in keys {
            let window = database_query::local::ReadWindow { start: key.clone(), end: Some(format!("{key}\0")) };
            self.load_txn_window(buf, Some(&window), observe)?;
        }
        Ok(())
    }

    /// Load the durable layout registry into the connection-wide cache.
    ///
    /// Deferred migrations keep earlier row layouts outside the record tree;
    /// sessions share this cache so a read can decode rows written before the
    /// current revision without touching the durable image per statement.
    pub(crate) fn sync_layout_history(&self) -> Result<()> {
        // The retained layouts are reserved metadata: reading them through the
        // metadata window keeps cold open page-bounded . A full snapshot
        // here would materialize every row of the database just to learn which
        // row layouts the catalog still decodes.
        let history = self.read_state_metadata()?.layout_history;
        *self.layout_history.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = history;
        Ok(())
    }

    /// Reconcile expired leases without materializing the whole record tree.
    ///
    /// Opening a database does not need every row. Leases live under one reserved
    /// key prefix, so only that window is read and the open cost stays
    /// proportional to the lease count instead of the database size. The rare
    /// case where a lease actually expired falls back to a full read, because
    /// publication replaces the durable image wholesale.
    pub(crate) fn reconcile_leases_on_open(&self) -> Result<()> {
        let _guard = self.commit_lock.lock().unwrap_or_else(|p| p.into_inner());
        let metadata = self.read_state_metadata()?;
        let window =
            database_query::local::ReadWindow { start: lease::LEASE_PREFIX.to_owned(), end: Some(format!("{}0", lease::LEASE_PREFIX)) };
        let mut leases = self.read_state_window_with_metadata(&window, metadata)?;
        let prior = snapshot::prior_records_of(&leases.records);
        if !lease::reconcile_expired_leases(&mut leases.records)? {
            return Ok(());
        }
        self.write_state_delta(leases, &prior)?;
        Ok(())
    }

    /// Read one record without materializing the record tree.
    ///
    /// A point read reaches the leaf that holds `key` and the reserved row that
    /// carries its expiry deadline, so the cost is two root-to-leaf paths instead
    /// of one map entry per record in the image. Reserved `__yydb/meta/` rows are
    /// not records and read as absent, like [`Self::read_state`].
    pub(crate) fn read_record_unlocked(&self, key: &str) -> Result<Option<Vec<u8>>> {
        // A root direct read takes the connection clock at its own instant:
        // this operation's instant is its snapshot .
        let now = self.now();
        if let Some(image) = self.pinned_image() {
            if ttl::is_expired(&image.records, key, now) {
                return Ok(None);
            }
            if self.is_single_file_yydb() && key.starts_with(EMBEDDED_OBJECT_PREFIX) {
                return Ok(None);
            }
            return Ok(image.records.get(key).cloned());
        }
        match self.backend.as_ref() {
            Backend::File { database, .. } => {
                let mut database = database.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                let deadline = database.get_record(&ttl::ttl_meta_key(key))?;
                if ttl::is_expired_bytes(deadline.as_deref(), now) {
                    return Ok(None);
                }
                if self.is_single_file_yydb() && key.starts_with(EMBEDDED_OBJECT_PREFIX) {
                    return Ok(None);
                }
                // A spilled record stores a chunk header in its cell: the
                // logical surface answers with the whole value, reassembled
                // from the chunk rows the header names. This is the same
                // physical decode the windowed reads perform, scoped to one
                // record so the point read stays flat.
                match database.get_record(key)? {
                    Some(value) if spill::is_spill_header(&value) => {
                        Ok(Some(spill::assemble_point(key, &value, |chunk| database.get_record(chunk))?))
                    }
                    other => Ok(other),
                }
            }
            Backend::Memory { state } => {
                let state = state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                if ttl::is_expired(&state.records, key, now) {
                    return Ok(None);
                }
                Ok(state.records.get(key).cloned())
            }
        }
    }

    /// Read at most `limit` records under `prefix` after `after` without
    /// materializing the record tree.
    ///
    /// The walk is bounded by the prefix window and by `limit`, so a first page
    /// costs one root-to-leaf path plus the leaves it covers. `after` keeps the
    /// exclusive continuation contract of the whole-state scan. Expired records
    /// are skipped by the same deadline-row authority the point read consults,
    /// so one scan page answers with exactly the records a `get` answers .
    pub(crate) fn read_prefix_unlocked(&self, prefix: &str, after: Option<&str>, limit: usize) -> Result<Vec<(String, Vec<u8>)>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let now = self.now();
        match self.backend.as_ref() {
            Backend::File { database, .. } => {
                let start = match after {
                    Some(cursor) if cursor >= prefix => cursor.to_owned(),
                    _ => prefix.to_owned(),
                };
                let end = Self::prefix_upper_bound(prefix);
                if end.as_ref().is_some_and(|end| start >= *end) {
                    return Ok(Vec::new());
                }
                // One extra row covers the cursor itself, which the walk sees
                // because tree ranges are inclusive at the lower bound. Rows the
                // whole-state scan does not expose are skipped here too, so the
                // walk is widened until `limit` records remain.
                let mut want = limit.saturating_add(1);
                let whole_table = prefix.is_empty();
                let rows = loop {
                    let mut database = database.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    let mut rows = database.scan_records(&start, end.as_deref(), want)?;
                    let fetched = rows.len();
                    rows.retain(|(key, _)| {
                        key.starts_with(prefix)
                            && after.is_none_or(|cursor| key.as_str() > cursor)
                            && !(self.is_single_file_yydb() && key.starts_with(EMBEDDED_OBJECT_PREFIX))
                            && !(whole_table && ttl::is_reserved_key(key))
                    });
                    // The deadline row is the expiry authority: consult it per
                    // candidate under the same lock, before assembly, so an
                    // expired record costs no chunk reads and the page stays
                    // aligned with the point-read verdict .
                    let mut visible: Vec<(String, Vec<u8>)> = Vec::with_capacity(rows.len());
                    for (key, value) in rows {
                        if ttl::is_expired_bytes(database.get_record(&ttl::ttl_meta_key(&key))?.as_deref(), now) {
                            continue;
                        }
                        visible.push((key, value));
                    }
                    // A spilled record stores a chunk header in its cell: the
                    // scan answers with whole values, reassembled from the
                    // chunk rows the headers name under the same lock so no
                    // concurrent publish can tear a chunk set mid-assembly.
                    for (key, value) in &mut visible {
                        if spill::is_spill_header(value) {
                            *value = spill::assemble_point(key, value, |chunk| database.get_record(chunk))?;
                        }
                    }
                    if visible.len() >= limit || fetched < want {
                        visible.truncate(limit);
                        break visible;
                    }
                    want = want.saturating_mul(2);
                };
                Ok(rows)
            }
            Backend::Memory { .. } => {
                let image = self.current_image()?;
                let whole_table = prefix.is_empty();
                Ok(image
                    .records
                    .range(prefix, None)
                    .take_while(|(key, _)| key.starts_with(prefix))
                    .filter(|(key, _)| after.is_none_or(|cursor| key.as_str() > cursor))
                    .filter(|(key, _)| !(whole_table && ttl::is_reserved_key(key)))
                    .filter(|(key, _)| !ttl::is_expired(&image.records, key, now))
                    .take(limit)
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect())
            }
        }
    }

    /// Smallest key above every key starting with `prefix`.
    pub(crate) fn prefix_upper_bound(prefix: &str) -> Option<String> {
        let chars: Vec<char> = prefix.chars().collect();
        for index in (0..chars.len()).rev() {
            if let Some(next) = char::from_u32(u32::from(chars[index]) + 1) {
                let mut end: String = chars[..index].iter().collect();
                end.push(next);
                return Some(end);
            }
        }
        None
    }

    /// Read reserved metadata only and decode the schema and contract without
    /// materializing a single table row.
    ///
    /// Reads use this as the first phase: the decoded contract tells the query
    /// layer which record-key window one statement can actually reach. On the
    /// memory backend the mirror already holds every row, so it serves the read
    /// directly. On the file backend the returned image holds reserved metadata
    /// rows only: the narrowed publication diffs against that partial shape, so
    /// the metadata cache (keyed by commit sequence) stays the source instead of
    /// cloning the whole mirror.
    pub(crate) fn read_state_metadata(&self) -> Result<State> {
        match self.backend.as_ref() {
            Backend::File { database, .. } => {
                let mut database = database.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                // The commit-sequence row is the identity of the durable
                // metadata image: every publish that can change typed metadata
                // bumps it, so a matching sequence means the cached decode is
                // byte-for-byte what a full metadata read would produce.
                let sequence = lease::meta_u64(database.get_meta(lease::META_COMMIT_SEQ)?.as_deref());
                let mut cache = self.metadata_cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some((cached, state)) = cache.as_ref() {
                    if *cached == sequence {
                        return Ok((**state).clone());
                    }
                }
                let state = snapshot::state_from_snapshot(&database.snapshot_windows(&[])?, &self.contract_cache)?;
                *cache = Some((sequence, std::sync::Arc::new(state.clone())));
                Ok(state)
            }
            Backend::Memory { .. } => {
                if let Some(image) = self.pinned_image() {
                    return Ok((*image).clone());
                }
                let state = match self.backend.as_ref() {
                    Backend::Memory { state } => state.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone(),
                    Backend::File { .. } => unreachable!(),
                };
                if !self.memory_budget_limited() {
                    let mut root = self.root.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    if root.is_none() {
                        *root = Some(std::sync::Arc::new(state.clone()));
                    }
                }
                Ok(state)
            }
        }
    }

    /// Read metadata plus the rows inside `window`, reusing already-decoded
    /// metadata instead of decoding the schema and contract a second time.
    ///
    /// The window is a **superset** of what the statement may read: execution
    /// still applies every filter, so an over-wide window can only cost extra
    /// reads and never change the result. Single-file `.yydb` images also pull
    /// the embedded object prefix, because
    /// [`Self::read_state`] would otherwise hand the resolver an incomplete
    /// object catalog.
    pub(crate) fn read_state_window_with_metadata(&self, window: &database_query::local::ReadWindow, metadata: State) -> Result<State> {
        match self.backend.as_ref() {
            Backend::File { database, .. } => {
                let mut windows = vec![RecordWindow { start: window.start.clone(), end: window.end.clone() }];
                windows.push(RecordWindow {
                    start: format!("{}{}", ttl::TTL_PREFIX, window.start),
                    end: Some(match &window.end {
                        Some(end) => format!("{}{}", ttl::TTL_PREFIX, end),
                        None => ttl::TTL_END.to_owned(),
                    }),
                });
                windows.push(spill_window());
                if self.is_single_file_yydb() {
                    windows.push(RecordWindow { start: EMBEDDED_OBJECT_PREFIX.to_owned(), end: Some(format!("{EMBEDDED_OBJECT_PREFIX}g")) });
                }
                let snapshot = {
                    let mut database = database.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    database.snapshot_windows(&windows)?
                };
                let mut state = snapshot::state_with_window(metadata, snapshot)?;
                if self.is_single_file_yydb() {
                    self.objects.take_embedded_records(&mut state.records)?;
                }
                Ok(state)
            }
            Backend::Memory { .. } => Ok(metadata),
        }
    }

    /// Read metadata plus a borrowed view of the rows inside `window`.
    ///
    /// Same window contract as [`Self::read_state_window_with_metadata`]: the
    /// window is a superset of every row the statement can read, and execution
    /// still filters inside it. The difference is that table rows stay in the
    /// decoded page images instead of being copied into a record map, so a
    /// window read pays one page handle per leaf instead of one map entry per
    /// row. Single-file `.yydb` images still pull the embedded object prefix into
    /// `state.records`, because the resolver and publication consume an owned
    /// object catalog.
    ///
    /// Returns no window for a memory-backed connection: that backend already
    /// keeps every row in `state.records`, so it needs no borrowed view.
    pub(crate) fn read_state_window_rows(
        &self,
        window: &database_query::local::ReadWindow,
        metadata: State,
    ) -> Result<(State, Option<database_storage::local::RowWindow>)> {
        match self.backend.as_ref() {
            Backend::File { database, .. } => {
                let mut windows = vec![RecordWindow { start: window.start.clone(), end: window.end.clone() }];
                // The TTL deadline rows of the statement's keys travel with the
                // window: the shared expiry filter reads them back out of
                // `state.records`, so a narrowed query answers with exactly the
                // rows a point read answers at the same instant .
                windows.push(RecordWindow {
                    start: format!("{}{}", ttl::TTL_PREFIX, window.start),
                    end: Some(match &window.end {
                        Some(end) => format!("{}{}", ttl::TTL_PREFIX, end),
                        None => ttl::TTL_END.to_owned(),
                    }),
                });
                if self.is_single_file_yydb() {
                    windows.push(RecordWindow { start: EMBEDDED_OBJECT_PREFIX.to_owned(), end: Some(format!("{EMBEDDED_OBJECT_PREFIX}g")) });
                }
                let (mut snapshot, rows) = {
                    let mut database = database.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    database.snapshot_windows_with_rows(&windows)?
                };
                // 借用行只在 `rows` 里，而 spill 拼装要求头和块同处 `records`：
                // 先把窗口行补进快照，`state_with_window` 里的拼装才能把超大行
                // 还原成整行，否则借用的页里只剩下一个 spill 头。
                let mut spilled = false;
                for row in rows.iter() {
                    if spill::is_spill_header(row?.bytes) {
                        spilled = true;
                    }
                }
                if spilled {
                    for row in rows.iter() {
                        let row = row?;
                        snapshot.records.insert(row.key.to_owned(), row.bytes.to_vec());
                    }
                }
                let mut state = snapshot::state_with_window(metadata, snapshot)?;
                if spilled {
                    if self.is_single_file_yydb() {
                        self.objects.take_embedded_records(&mut state.records)?;
                    }
                    return Ok((state, None));
                }
                if self.is_single_file_yydb() {
                    for row in rows.iter() {
                        let row = row?;
                        if row.key.starts_with(EMBEDDED_OBJECT_PREFIX) {
                            state.records.insert(row.key.to_owned(), row.bytes.to_vec());
                        }
                    }
                    self.objects.take_embedded_records(&mut state.records)?;
                }
                Ok((state, Some(rows)))
            }
            // Memory-backed connections already hold every row in `metadata`.
            Backend::Memory { .. } => Ok((metadata, None)),
        }
    }

    /// Read reserved metadata plus exactly the rows inside `windows`, together
    /// with what the image held for them before the statement ran.
    ///
    /// A single-key window is `[key, key + NUL)`, so the record tree descends to
    /// that leaf per key instead of walking every row. A single-file image also
    /// pulls the embedded object prefix, because publication has to know which
    /// object records are already durable.
    fn read_state_windows(&self, windows: &[database_query::local::ReadWindow]) -> Result<(State, snapshot::PriorRecords)> {
        let metadata = self.read_state_metadata()?;
        self.read_state_windows_with_metadata(windows, metadata)
    }

    /// Read metadata plus exactly the rows inside `windows`, reusing
    /// already-decoded metadata.
    pub(crate) fn read_state_windows_with_metadata(
        &self,
        windows: &[database_query::local::ReadWindow],
        metadata: State,
    ) -> Result<(State, snapshot::PriorRecords)> {
        match self.backend.as_ref() {
            Backend::File { database, .. } => {
                let mut record_windows: Vec<RecordWindow> =
                    windows.iter().map(|window| RecordWindow { start: window.start.clone(), end: window.end.clone() }).collect();
                if self.is_single_file_yydb() {
                    record_windows
                        .push(RecordWindow { start: EMBEDDED_OBJECT_PREFIX.to_owned(), end: Some(format!("{EMBEDDED_OBJECT_PREFIX}g")) });
                }
                let mut snapshot = {
                    let mut database = database.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    database.snapshot_windows(&record_windows)?
                };
                let owners: Vec<String> = snapshot
                    .records
                    .iter()
                    .filter(|(key, value)| !spill::is_spill_key(key) && spill::is_spill_header(value))
                    .map(|(key, _)| key.clone())
                    .collect();
                for owner in owners {
                    let (start, end) = spill::chunk_window(&owner);
                    let chunks = {
                        let mut database = database.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                        database.snapshot_windows(&[RecordWindow { start, end: Some(end) }])?
                    };
                    snapshot.records.extend(chunks.records);
                }
                // The delta needs what the image stored for these rows, so the
                // pre-image is taken before spilled chunks are folded back into
                // their records.
                let prior = snapshot::prior_records(&snapshot.records);
                // The spill window is global, so the snapshot also carries the
                // chunk rows of records outside the statement windows. The fold
                // drops every chunk row, and a chunk whose header was not read
                // has nothing to fold into: without carrying those rows through
                // by hand, the delta would name them as deletes and destroy the
                // untouched records' spilled values. A chunk is owned when its
                // header is in the snapshot and declares the chunk count.
                let mut owned: BTreeSet<String> = BTreeSet::new();
                for (key, value) in &snapshot.records {
                    if spill::is_spill_key(key) || !spill::is_spill_header(value) {
                        continue;
                    }
                    for index in 0.. {
                        let chunk = spill::chunk_key(key, index);
                        if !snapshot.records.contains_key(&chunk) {
                            break;
                        }
                        owned.insert(chunk);
                    }
                }
                let orphans: Vec<(String, Vec<u8>)> = snapshot
                    .records
                    .iter()
                    .filter(|(key, _)| spill::is_spill_key(key) && !owned.contains(key.as_str()))
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect();
                let mut state = snapshot::state_with_window(metadata, snapshot)?;
                for (key, value) in orphans {
                    state.records.insert(key, value);
                }
                if self.is_single_file_yydb() {
                    self.objects.take_embedded_records(&mut state.records)?;
                }
                Ok((state, prior))
            }
            Backend::Memory { .. } => {
                let image = self.current_image()?;
                let prior = snapshot::prior_records_of(&image.records);
                Ok(((*image).clone(), prior))
            }
        }
    }

    /// Pin a storage page view and decode its generation's metadata .
    ///
    /// Opening a file-backed read view costs the generation handle plus the
    /// reserved metadata window: the record tree is never walked and the whole
    /// image is never materialized. The returned sequence is the commit
    /// counter of the pinned generation, read from the same metadata.
    ///
    /// Returns `None` when the handle is frozen on an unconfirmed publication:
    /// the resident image then describes a prefix whose outcome is not yet
    /// confirmed , and the check runs under the same lock as the pin,
    /// so a publish cannot slip an unconfirmed generation in between.
    pub(crate) fn open_pinned_view(&self) -> Result<Option<(std::sync::Arc<PageView>, std::sync::Arc<State>, u64)>> {
        let Backend::File { database, .. } = self.backend.as_ref() else {
            return Err(Error::Unsupported("pinned page views require a file-backed connection"));
        };
        let (view, snapshot) = {
            let database = database.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if database.is_frozen() {
                return Ok(None);
            }
            let view = std::sync::Arc::new(database.page_view());
            let snapshot = database.view_snapshot_windows(&view, &[])?;
            (view, snapshot)
        };
        let state = snapshot::state_from_snapshot(&snapshot, &self.contract_cache)?;
        let sequence = lease::read_u64_meta(&state.records, lease::META_COMMIT_SEQ);
        Ok(Some((view, std::sync::Arc::new(state), sequence)))
    }

    /// Point read through a pinned page view .
    ///
    /// The cost is the root-to-leaf paths of the pinned generation that name
    /// the deadline row and the record itself — plus the chunk leaves when the
    /// record spilled — never a materialization of the image. The expiry
    /// verdict uses the view's pinned instant, like every other read surface
    /// .
    pub(crate) fn view_read_record(&self, view: &PageView, key: &str, now: u64) -> Result<Option<Vec<u8>>> {
        let Backend::File { database, .. } = self.backend.as_ref() else {
            return Err(Error::Unsupported("pinned page views require a file-backed connection"));
        };
        let database = database.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let deadline = database.view_get_record(view, &ttl::ttl_meta_key(key))?;
        if ttl::is_expired_bytes(deadline.as_deref(), now) {
            return Ok(None);
        }
        if self.is_single_file_yydb() && key.starts_with(EMBEDDED_OBJECT_PREFIX) {
            return Ok(None);
        }
        match database.view_get_record(view, key)? {
            Some(value) if spill::is_spill_header(&value) => {
                Ok(Some(spill::assemble_point(key, &value, |chunk| database.view_get_record(view, chunk))?))
            }
            other => Ok(other),
        }
    }

    /// Paged prefix scan through a pinned page view .
    ///
    /// The walk is bounded by the prefix window and the page limit, resolving
    /// every page at the pinned generation, so a long-lived view never pays
    /// for the image behind it. The filters and the deadline-row expiry
    /// authority match [`Self::read_prefix_unlocked`] exactly .
    pub(crate) fn view_scan_page(&self, view: &PageView, prefix: &str, after: Option<&str>, limit: usize, now: u64) -> Result<Vec<(String, Vec<u8>)>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let Backend::File { database, .. } = self.backend.as_ref() else {
            return Err(Error::Unsupported("pinned page views require a file-backed connection"));
        };
        let start = match after {
            Some(cursor) if cursor >= prefix => cursor.to_owned(),
            _ => prefix.to_owned(),
        };
        let end = Self::prefix_upper_bound(prefix);
        if end.as_ref().is_some_and(|end| start >= *end) {
            return Ok(Vec::new());
        }
        let database = database.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut want = limit.saturating_add(1);
        let whole_table = prefix.is_empty();
        let rows = loop {
            let mut rows = database.view_scan_records(view, &start, end.as_deref(), want)?;
            let fetched = rows.len();
            rows.retain(|(key, _)| {
                key.starts_with(prefix)
                    && after.is_none_or(|cursor| key.as_str() > cursor)
                    && !(self.is_single_file_yydb() && key.starts_with(EMBEDDED_OBJECT_PREFIX))
                    && !(whole_table && ttl::is_reserved_key(key))
            });
            let mut visible: Vec<(String, Vec<u8>)> = Vec::with_capacity(rows.len());
            for (key, value) in rows {
                if ttl::is_expired_bytes(database.view_get_record(view, &ttl::ttl_meta_key(&key))?.as_deref(), now) {
                    continue;
                }
                visible.push((key, value));
            }
            for (key, value) in &mut visible {
                if spill::is_spill_header(value) {
                    *value = spill::assemble_point(key, value, |chunk| database.view_get_record(view, chunk))?;
                }
            }
            if visible.len() >= limit || fetched < want {
                visible.truncate(limit);
                break visible;
            }
            want = want.saturating_mul(2);
        };
        Ok(rows)
    }

    /// Materialize one pinned generation's rows for a statement window .
    ///
    /// Same window contract as [`Self::read_state_window_rows`] — the statement
    /// window plus the deadline rows it needs for the expiry verdict, the
    /// spill chunks that complete oversized values, and the embedded object
    /// catalog on a single-file image — but every page resolves through the
    /// pinned view, so the rows describe exactly the generation the handle
    /// pinned. `window = None` means the plan cannot name its windows: the
    /// pinned generation is scanned in full, bounded by its pages, never by
    /// installing a whole-image mirror.
    pub(crate) fn view_window_state(&self, view: &PageView, metadata: &State, window: Option<&database_query::local::ReadWindow>) -> Result<State> {
        self.view_window_state_inner(view, metadata, window, true)
    }

    /// Load a pinned window for a write transaction. Embedded object rows stay
    /// in the record base: they are durable-side rows, and retaining them lets
    /// commit preparation distinguish them from newly embedded objects.
    fn view_txn_window_state(&self, view: &PageView, metadata: &State, window: Option<&database_query::local::ReadWindow>) -> Result<State> {
        self.view_window_state_inner(view, metadata, window, false)
    }

    fn view_window_state_inner(
        &self,
        view: &PageView,
        metadata: &State,
        window: Option<&database_query::local::ReadWindow>,
        take_objects: bool,
    ) -> Result<State> {
        let Backend::File { database, .. } = self.backend.as_ref() else {
            return Err(Error::Unsupported("pinned page views require a file-backed connection"));
        };
        let windows = match window {
            Some(window) => {
                vec![
                    RecordWindow { start: window.start.clone(), end: window.end.clone() },
                    RecordWindow {
                        start: format!("{}{}", ttl::TTL_PREFIX, window.start),
                        end: Some(match &window.end {
                            Some(end) => format!("{}{}", ttl::TTL_PREFIX, end),
                            None => ttl::TTL_END.to_owned(),
                        }),
                    },
                ]
            }
            None => vec![RecordWindow { start: String::new(), end: None }],
        };
        let snapshot = {
            let database = database.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut snapshot = database.view_snapshot_windows(view, &windows)?;
            // Chunk names include the encoded owner key, so an oversized value
            // needs only its own chunk leaves. Discover the headers in the
            // statement window first instead of reading the global spill
            // prefix for every point statement.
            let owners: Vec<String> = snapshot
                .records
                .iter()
                .filter(|(key, value)| !spill::is_spill_key(key) && spill::is_spill_header(value))
                .map(|(key, _)| key.clone())
                .collect();
            for owner in owners {
                let start = spill::chunk_key(&owner, 0);
                let encoded_len = start.len().saturating_sub(6);
                let end = format!("{}{}", &start[..encoded_len], "~");
                let chunks = database.view_snapshot_windows(view, &[RecordWindow { start, end: Some(end) }])?;
                snapshot.records.extend(chunks.records);
            }
            if self.is_single_file_yydb() {
                let objects = database.view_snapshot_windows(
                    view,
                    &[RecordWindow { start: EMBEDDED_OBJECT_PREFIX.to_owned(), end: Some(format!("{EMBEDDED_OBJECT_PREFIX}g")) }],
                )?;
                snapshot.records.extend(objects.records);
            }
            snapshot
        };
        let mut state = snapshot::state_with_window(metadata.clone(), snapshot)?;
        if take_objects && self.is_single_file_yydb() {
            self.objects.take_embedded_records(&mut state.records)?;
        }
        state.partial_records = true;
        Ok(state)
    }

    pub(crate) fn read_state(&self) -> Result<State> {
        if let Some(image) = self.pinned_image() {
            return Ok((*image).clone());
        }
        let mut state = match self.backend.as_ref() {
            Backend::File { database, .. } => {
                let mut database = database.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                snapshot::state_from_snapshot(&database.snapshot()?, &self.contract_cache)?
            }
            Backend::Memory { state } => state.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone(),
        };
        if self.is_single_file_yydb() {
            self.objects.take_embedded_records(&mut state.records)?;
        }
        // The decode is the complete committed image, so it becomes the mirror
        // unless a publish installed a newer one while this read ran. A
        // configured memory budget keeps the mirror cold.
        if !self.memory_budget_limited() {
            let mut root = self.root.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if root.is_none() {
                *root = Some(std::sync::Arc::new(state.clone()));
            }
        }
        Ok(state)
    }

    /// Publish a state snapshot, advancing the durable commit sequence by one.
    ///
    /// This is the single publish point for every durable state change, so the
    /// `__yydb/meta/commit_sequence` record doubles as the transaction fencing
    /// base: `begin` captures it and `commit` refuses to publish once it moved.
    pub(crate) fn write_state(&self, state: &State) -> Result<database_types::CommitSequence> {
        // Sequence allocation is monotonic from the current committed image,
        // never from the passed state's own copy: a stale state (a transaction
        // buffer) must not rewind or duplicate the sequence .
        let current = self.current_image()?;
        let sequence = lease::read_u64_meta(&current.records, lease::META_COMMIT_SEQ) + 1;
        self.write_state_at(state, sequence)
    }

    /// Whole-image publish carrying a caller-allocated commit sequence. The
    /// group-commit leader uses this to hand a wholesale member the next
    /// sequence of the group's progressive view.
    pub(crate) fn write_state_at(&self, state: &State, sequence: database_types::CommitSequence) -> Result<database_types::CommitSequence> {
        self.write_state_scoped(state, sequence, None)
    }

    /// Catalog (DDL) publish scoped to the tables the change moved. Open delta
    /// transactions that touch none of them stay validatable and commit in
    /// parallel; the publish itself still fences the tables it rewrote .
    pub(crate) fn write_state_tables(&self, state: &State, tables: &BTreeSet<String>) -> Result<database_types::CommitSequence> {
        let current = self.current_image()?;
        let sequence = lease::read_u64_meta(&current.records, lease::META_COMMIT_SEQ) + 1;
        self.write_state_scoped(state, sequence, Some(tables))
    }

    /// Shared whole-image publication body. `catalog_tables` selects the
    /// conflict-index scope: `None` raises the whole-database fence (the
    /// change set cannot be named), `Some(tables)` records the catalog version
    /// of exactly those tables.
    fn write_state_scoped(&self, state: &State, sequence: database_types::CommitSequence, catalog_tables: Option<&BTreeSet<String>>) -> Result<database_types::CommitSequence> {
        let mut state = state.clone();
        lease::write_u64_meta(&mut state.records, lease::META_COMMIT_SEQ, sequence);
        let mut durable = state.clone();
        if self.is_single_file_yydb() {
            self.objects.embed_into(&mut durable.records)?;
        }
        match self.backend.as_ref() {
            Backend::File { database, .. } => {
                let blob_objects = if self.path().is_some_and(is_yydx_main_path) && self.journal_mode() == JournalMode::Wal {
                    Some(self.objects())
                }
                else {
                    None
                };
                let mut database = database.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                let next = snapshot::snapshot_from_state(&durable)?;
                let blob_refs = match blob_objects {
                    Some(objects) => {
                        let before = database.snapshot()?.records;
                        snapshot::blob_deltas(&before, &next.records, objects)?
                    }
                    None => Vec::new(),
                };
                database.commit(&next, &blob_refs)?;
            }
            Backend::Memory { state: slot } => {
                let mut current = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                let previous = super::state_memory_bytes(&current);
                self.ensure_state_fits_memory_budget(previous, &durable)?;
                *current = durable.clone();
            }
        }
        // The publish advanced the durable image, so the mirror carries exactly
        // what the next read would decode: the logical rows (without embedded
        // object records on a single-file image) under the new sequence. This
        // is the whole-image path, so the mirror is installed compacted.
        let mut image = if self.is_single_file_yydb() { state } else { durable };
        image.records = RecordSet::from_map(image.records.materialize());
        self.install_root(std::sync::Arc::new(image));
        match catalog_tables {
            // A catalog publish names the tables it moved; transactions that
            // touch none of them are not fenced .
            Some(tables) => self.note_publish_catalog(tables, sequence),
            // An un-nameable whole-image publish changed every key the conflict
            // index could name.
            None => self.note_publish_wholesale(sequence),
        }
        Ok(sequence)
    }

    /// Publish only the records one narrowed write changed.
    ///
    /// `prior` holds what the image contained for the keys the statement could
    /// reach, so the published delta is the exact change set and publication
    /// never scans the record tree to discover what changed.
    pub(crate) fn write_state_delta(&self, mut state: State, prior: &snapshot::PriorRecords) -> Result<database_types::CommitSequence> {
        if self.is_single_file_yydb() {
            self.objects.embed_inflight_into(&mut state.records, &prior.objects)?;
        }
        let sequence = lease::bump_commit_sequence(&mut state.records);
        let next = snapshot::snapshot_from_state(&state)?;
        let delta = snapshot::record_delta(&next.records, prior);
        match self.backend.as_ref() {
            Backend::File { database, .. } => {
                let mut database = database.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                database.commit_delta(&next.metadata, &delta, &[])?;
            }
            Backend::Memory { state: slot } => {
                let mut current = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                let previous = super::state_memory_bytes(&current);
                self.ensure_state_fits_memory_budget(previous, &state)?;
                *current = state.clone();
            }
        }
        // Reaching this point means the storage barrier confirmed the publish.
        // A failed file commit returns before touching the resident mirror.
        // The mirror must describe the new durable image. The narrowed state
        // only holds metadata plus the statement's windows, so fold exactly the
        // rows its overlay staged into the pinned image instead of installing a
        // partial map.
        self.merge_root_window(&state, sequence);
        self.note_publish(delta.puts.iter().map(|(key, _)| key.clone()).chain(delta.deletes.iter().cloned()), sequence);
        Ok(sequence)
    }

    /// Fold one narrowed publish's staged rows into the committed mirror.
    ///
    /// A narrowed write only ever touches rows inside its windows, and those
    /// rows are exactly the entries its record overlay staged (metadata, spill
    /// chunk and embedded object rows are durable-side families the logical
    /// mirror never holds). Keys outside the overlay are untouched, so the old
    /// image stays valid for them and the new image is the old one with the
    /// staged rows published through the overlay's own compaction rule. With no
    /// warm mirror to extend, the next full read refills it.
    fn merge_root_window(&self, state: &State, sequence: u64) {
        let Some(current) = self.pinned_image() else {
            return;
        };
        let mut changes: BTreeMap<String, Option<Vec<u8>>> = BTreeMap::new();
        changes.insert(lease::META_COMMIT_SEQ.to_owned(), Some(sequence.to_le_bytes().to_vec()));
        if let Some(overlay) = state.records.overlay() {
            for (key, staged) in overlay {
                if key.starts_with(snapshot::META_PREFIX) || key.starts_with(EMBEDDED_OBJECT_PREFIX) || spill::is_spill_key(key) {
                    continue;
                }
                if state.records.get(key) != current.records.get(key) {
                    changes.insert(key.clone(), staged.clone());
                }
            }
        }
        let image = State { records: current.records.published(changes), ..(*current).clone() };
        self.install_root(std::sync::Arc::new(image));
    }

    /// Apply one write and publish only its records when the statement names
    /// the rows it can touch.
    ///
    /// `txn` selects the execution context: `Some(buffer)` runs the statement
    /// against the transaction's private buffer and journals the change, so
    /// nothing publishes until the handle commits; `None` runs the root
    /// auto-commit path against the durable image.
    ///
    /// `plan` receives the active state plus whether that state already holds
    /// every row, and returns the record windows the statement can reach, or
    /// `None` when that cannot be proven. Holding every row matters for a table
    /// with uniqueness rules: the rule compares against the whole table, and only
    /// the narrowed read needs that table dragged into the window. A transaction
    /// buffer already holds every row, so its statements apply in place inside
    /// the window instead of cloning the whole state per write.
    pub(crate) fn mutate_narrowed_write<P, F, T>(&self, txn: Option<&mut TxnBuffer>, plan: P, f: F) -> Result<database_types::CommitSequence>
    where
        P: FnOnce(&State, bool) -> Result<(Option<Vec<database_query::local::ReadWindow>>, T)>,
        F: FnOnce(&mut State, T) -> Result<()>,
    {
        if let Some(buf) = txn {
            // A page-backed buffer plans from its pinned metadata. It may not
            // claim to hold every row merely because it owns an overlay.
            let holds_every_row = buf.pages.is_none();
            let (windows, prepared) = plan(&buf.state, holds_every_row)?;
            let Some(windows) = windows else {
                if buf.pages.is_some() {
                    return Err(Error::Unsupported(
                        "a file-backed transaction cannot publish an unprovable wholesale write; narrow the statement or use explicit maintenance",
                    ));
                }
                f(&mut buf.state, prepared)?;
                buf.journal.wholesale = true;
                return Ok(0);
            };
            if buf.pages.is_some() {
                for window in &windows {
                    self.load_txn_window(buf, Some(window), false)?;
                }
            }
            Self::mutate_buffer_windows(buf, &windows, |state| f(state, prepared))?;
            return Ok(0);
        }
        if matches!(self.backend.as_ref(), Backend::File { .. }) {
            let metadata = self.read_state_metadata()?;
            let (windows, prepared) = plan(&metadata, false)?;
            let Some(windows) = windows
            else {
                return Err(Error::Unsupported(
                    "a file-backed root write cannot prove its record windows; narrow the statement or use explicit maintenance",
                ));
            };
            let (mut state, prior) = self.read_state_windows_with_metadata(&windows, metadata)?;
            if let Err(error) = f(&mut state, prepared) {
                // A failed statement publishes nothing. Index maintenance for
                // the root SQL path is cleaned up by the statement closure
                // itself, scoped to the tables the statement names; a
                // transaction statement never touches the shared cache at all.
                return Err(error);
            }
            let sequence = self.write_state_delta(state, &prior)?;
            return Ok(sequence);
        }
        // A memory image already holds every row in the mirror, so the root
        // path applies the statement to the complete image and publishes it.
        let mut state = self.read_state()?;
        let (_, prepared) = plan(&state, true)?;
        f(&mut state, prepared)?;
        self.write_state(&state)
    }

    /// Apply `f` to the transaction buffer in place and undo it inside
    /// `windows` if `f` fails.
    ///
    /// The rows inside the windows are copied first, so a failing statement
    /// leaves the transaction exactly as it was without cloning the whole
    /// record map per write. The window copy is the only per-statement state
    /// cost, and it is bounded by what the statement can reach.
    fn mutate_buffer_windows<F>(buf: &mut TxnBuffer, windows: &[database_query::local::ReadWindow], f: F) -> Result<()>
    where
        F: FnOnce(&mut State) -> Result<()>,
    {
        let prior = window_rows(&buf.state.records, windows);
        let prior_map: BTreeMap<String, Option<Vec<u8>>> = prior.iter().map(|(key, value)| (key.clone(), Some(value.clone()))).collect();
        match f(&mut buf.state) {
            Ok(()) => {
                // Only values that actually differ become writes. A cold-rule
                // window may contain an entire table for uniqueness checks;
                // naming every loaded row as changed would falsely conflict
                // with unrelated writers and make the WAL scale with reads.
                let after = window_rows(&buf.state.records, windows);
                let after_map: BTreeMap<String, Option<Vec<u8>>> = after.iter().map(|(key, value)| (key.clone(), Some(value.clone()))).collect();
                let mut touched: BTreeSet<String> = prior_map.keys().chain(after_map.keys()).cloned().collect();
                if let Some(overlay) = buf.state.records.overlay() {
                    touched.extend(overlay.keys().filter(|key| windows.iter().any(|window| key.as_str() >= window.start.as_str() && window.end.as_deref().is_none_or(|end| key.as_str() < end))).cloned());
                }
                for key in touched {
                    let old = prior_map.get(&key).and_then(|value| value.as_ref());
                    let new = after_map.get(&key).and_then(|value| value.as_ref());
                    if old == new {
                        continue;
                    }
                    if buf.journal.keys.insert(key.clone())
                        && let Some(value) = old
                        && !ttl::is_expired(&buf.state.records, &key, buf.snapshot_now)
                    {
                        buf.journal.prior.insert(key, value.clone());
                    }
                }
                Ok(())
            }
            Err(error) => {
                restore_window_rows(&mut buf.state.records, windows, prior);
                Err(error)
            }
        }
    }

    /// Prepare one open transaction's change set against the progressive image.
    ///
    /// The journal already holds the first pre-image of every touched key, so
    /// the user-row delta is a pure in-memory diff against it. The durable
    /// image is read only for the embedded object prefix, which tells publication
    /// which content-addressed object rows are already there. Metadata rows are
    /// rewritten as a group, like every other publication. The new mirror is the
    /// progressive image with the transaction's overlay published on top, so the
    /// publication never forks a whole record map .
    ///
    /// This is the *prepare* stage of the commit pipeline: it names the exact
    /// durable change set and the mirror it implies, but publishes nothing.
    /// The group-commit coordinator runs one durability barrier over every
    /// prepared member, then installs the merged image once (publish after
    /// durable) and records each member's keys in the conflict index.
    pub(crate) fn prepare_transaction_delta(&self, buf: &TxnBuffer, current: &std::sync::Arc<State>) -> Result<PreparedDelta> {
        // The commit sequence is allocated monotonically from the progressive
        // image the group leader is validating against, never from the
        // transaction's own base: two transactions that share a base must
        // still receive distinct, strictly increasing sequences , and a
        // late publish whose sequence equals a reader's base would otherwise
        // slip past the "record > base" range check. Inside a group the leader
        // hands each member the next sequence in arrival order (current+1..).
        let sequence = lease::read_u64_meta(&current.records, lease::META_COMMIT_SEQ) + 1;
        let mut durable = buf.state.clone();
        lease::write_u64_meta(&mut durable.records, lease::META_COMMIT_SEQ, sequence);
        if buf.pages.is_some() {
            self.objects.embed_inflight_into(&mut durable.records, &buf.loaded_objects)?;
        }
        else {
            self.objects.embed_into(&mut durable.records)?;
        }
        // Commit authority is one root : a delta transaction that staged
        // no metadata of its own publishes the *current* root metadata with its
        // row delta, so an unrelated DDL that landed after its base survives
        // the delta publish instead of being rewound to the base image. A
        // buffer that did stage metadata (a typed change or a raw reserved-row
        // write) publishes its own, and validation has already fenced it
        // against every catalog move it cannot name.
        let carries_root_metadata = !buf.metadata_dirty
            && !buf.journal.keys.iter().any(|key| key.starts_with(snapshot::META_PREFIX))
            && !buf.journal.observed.iter().any(|key| key.starts_with(snapshot::META_PREFIX));
        let metadata = if carries_root_metadata {
            let mut metadata = snapshot::metadata_from_state(current)?;
            metadata.insert(lease::META_COMMIT_SEQ.as_bytes().to_vec(), sequence.to_le_bytes().to_vec());
            metadata
        }
        else {
            snapshot::metadata_from_state(&durable)?
        };
        let prior = if buf.pages.is_some() {
            snapshot::PriorRecords { rows: BTreeMap::new(), objects: buf.loaded_objects.clone() }
        }
        else {
            let (_, prior) = self.read_state_windows(&[])?;
            prior
        };
        let mut delta = database_storage::local::snapshot::RecordDelta::default();
        for key in &buf.journal.keys {
            match (durable.records.get(key), buf.journal.prior.get(key)) {
                (Some(value), Some(old)) if value == old => {}
                (Some(value), _) => {
                    let (header, chunks) = spill::encode_one(key, value);
                    delta.puts.push((key.clone(), header));
                    delta.puts.extend(chunks);
                }
                (None, Some(_)) => delta.deletes.push(key.clone()),
                (None, None) => {}
            }
            // A rewrite that no longer needs every former chunk must drop the
            // tail rows, because chunk names are deterministic and the record
            // delta only names the keys it knows changed.
            if let Some(old) = buf.journal.prior.get(key) {
                let keep = durable.records.get(key).map(|value| spill::chunk_count(value.len())).unwrap_or(0);
                for index in keep..spill::chunk_count(old.len()) {
                    delta.deletes.push(spill::chunk_key(key, index));
                }
            }
        }
        // Embedded object rows are content addressed, so an absent key means an
        // object the image does not carry yet and an existing key is unchanged.
        let mut new_objects: BTreeMap<String, Option<Vec<u8>>> = BTreeMap::new();
        if let Some(overlay) = durable.records.overlay() {
            for (key, value) in overlay {
                if key.starts_with(EMBEDDED_OBJECT_PREFIX) && !prior.objects.contains(key) {
                    delta.puts.push((key.clone(), value.clone().unwrap_or_default()));
                    new_objects.insert(key.clone(), value.clone());
                }
            }
        }
        // The mirror change set names exactly what this transaction moved: the
        // journal keys at their final values, the new commit sequence row, and
        // the freshly embedded object rows. On a memory image the object rows
        // belong to the records map as much as to the durable one; on a
        // single-file image they are durable-side only, so they stay out of the
        // mirror.
        let mut changes: BTreeMap<String, Option<Vec<u8>>> = BTreeMap::new();
        for key in &buf.journal.keys {
            changes.insert(key.clone(), durable.records.get(key).cloned());
        }
        changes.insert(lease::META_COMMIT_SEQ.to_owned(), Some(sequence.to_le_bytes().to_vec()));
        if !self.is_single_file_yydb() {
            changes.extend(new_objects);
        }
        let image = if buf.pages.is_some() {
            let mut records = if current.partial_records {
                current.records.clone()
            }
            else {
                RecordSet::default()
            };
            let mut staged = current.records.overlay_owned();
            staged.extend(changes);
            records.set_overlay(staged);
            State {
                records,
                partial_records: true,
                ..if carries_root_metadata { (**current).clone() } else { buf.state.clone() }
            }
        }
        else {
            State {
                records: current.records.published(changes),
                ..if carries_root_metadata { (**current).clone() } else { buf.state.clone() }
            }
        };
        // The unique-key cache segments this member moves: every journal key that
        // names a table row, with its pre-image and post-image bytes. The
        // coordinator folds these into the shared index after the barrier, so a
        // commit keeps the cache warm for untouched keys instead of dropping it.
        let mut rows: Vec<RowSegment> = Vec::new();
        for key in &buf.journal.keys {
            let Some((table, pk)) = super::row_key_parts(key) else { continue };
            rows.push(RowSegment { table: table.to_owned(), pk: pk.to_owned(), old: buf.journal.prior.get(key).cloned(), new: durable.records.get(key).cloned() });
        }
        Ok(PreparedDelta {
            sequence,
            metadata,
            delta,
            keys: buf.journal.keys.iter().cloned().collect(),
            rows,
            image: std::sync::Arc::new(image),
        })
    }
}

/// One committed row move, named for unique-key cache maintenance.
pub(crate) struct RowSegment {
    /// Storage table the row belongs to.
    pub(crate) table: String,
    /// Primary-key text the record key carries.
    pub(crate) pk: String,
    /// Encoded row bytes before the commit, `None` when the row is new.
    pub(crate) old: Option<Vec<u8>>,
    /// Encoded row bytes after the commit, `None` when the row is deleted.
    pub(crate) new: Option<Vec<u8>>,
}

/// One transaction's durable change set named by the prepare stage, waiting
/// for the group's single durability barrier.
pub(crate) struct PreparedDelta {
    /// Commit sequence this member carries.
    pub(crate) sequence: u64,
    /// Reserved metadata rows published with the member.
    pub(crate) metadata: BTreeMap<Vec<u8>, Vec<u8>>,
    /// Exact record change set.
    pub(crate) delta: database_storage::local::snapshot::RecordDelta,
    /// Journal keys to record in the conflict index once the barrier passed.
    pub(crate) keys: Vec<String>,
    /// Table rows this member moved, for unique-key cache maintenance.
    pub(crate) rows: Vec<RowSegment>,
    /// Mirror image implied by publishing this member on the progressive view.
    pub(crate) image: std::sync::Arc<State>,
}

/// Rows inside `windows`, copied so a failing statement can restore them.
fn window_rows(records: &RecordSet, windows: &[database_query::local::ReadWindow]) -> Vec<(String, Vec<u8>)> {
    let mut rows = Vec::new();
    for window in windows {
        rows.extend(records.range(&window.start, window.end.as_deref()).map(|(key, value)| (key.clone(), value.clone())));
    }
    rows
}

/// Restore `records` inside `windows` to exactly `prior`.
fn restore_window_rows(records: &mut RecordSet, windows: &[database_query::local::ReadWindow], prior: Vec<(String, Vec<u8>)>) {
    let keep: BTreeSet<&str> = prior.iter().map(|(key, _)| key.as_str()).collect();
    for (key, _) in window_rows(records, windows) {
        if !keep.contains(key.as_str()) {
            records.remove(&key);
        }
    }
    for (key, value) in prior {
        records.insert(key, value);
    }
}

/// Physical read-view invariant (storage wrap-up audit).
///
/// The logical mirror a [`ReadView`](super::ReadView) pins carries whole
/// committed values only: spill chunk rows and embedded object rows are
/// durable-side families the mirror never holds, and every publish path
/// ([`write_state_at`], [`write_state_delta`], the group's
/// [`prepare_transaction_delta`]) installs images through the assembling
/// decode or the whole-value overlay. A pinned view therefore never re-reads a
/// folded page: budget-forced folds and explicit checkpoints move durable
/// WAL/main bytes the view does not consult. The only post-pin disk path is
/// the content-addressed blob tree of a `.yydx` object store, whose files are
/// immutable and never rewritten by folding or page reuse.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_committed_mirror_holds_no_physical_spill_rows() {
        let dir = std::env::temp_dir().join(format!("yydb-mirror-shape-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("main.yydb");
        let conn = Connection::open(&path).unwrap();
        conn.ensure_schema("table Doc { @@id: i64, body: utf8 }").unwrap();
        let big: String = (0..5_000).map(|index| (b'a' + (index % 26) as u8) as char).collect();
        conn.execute_vos_write(&format!(r#"Doc.insert({{ id: 1, body: "{big}" }})"#)).unwrap();
        conn.put("cache/blob", vec![7_u8; 4_000]).unwrap();

        let image = conn.pinned_image().expect("publishes warm the mirror");
        for (key, value) in image.records.iter() {
            assert!(!spill::is_spill_key(key), "the mirror must not name chunk rows: {key}");
            assert!(!spill::is_spill_header(value), "the mirror must not hold a spill header: {key}");
        }
        assert_eq!(image.records.get("cache/blob").map(Vec::as_slice), Some(&vec![7_u8; 4_000][..]), "the mirror answers the whole value");
        drop(image);

        // A narrowed publish keeps the invariant: the folded overlay rows are
        // whole values, not physical headers.
        conn.execute_vos_write(r#"Doc.insert({ id: 2, body: "small" })"#).unwrap();
        let image = conn.pinned_image().unwrap();
        for (key, value) in image.records.iter() {
            assert!(!spill::is_spill_key(key), "a narrowed mirror update must not stage chunk rows: {key}");
            assert!(!spill::is_spill_header(value), "a narrowed mirror update must not stage headers: {key}");
        }
        drop(image);

        // A transaction publish keeps it too (group path through
        // prepare_transaction_delta).
        let mut txn = conn.begin_write().unwrap();
        txn.put("cache/txn", vec![9_u8; 3_000]).unwrap();
        txn.commit().unwrap();
        let image = conn.pinned_image().unwrap();
        for (key, value) in image.records.iter() {
            assert!(!spill::is_spill_key(key), "a transaction publish must not stage chunk rows: {key}");
            assert!(!spill::is_spill_header(value), "a transaction publish must not stage headers: {key}");
        }
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
