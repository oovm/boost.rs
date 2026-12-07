use crate::engine::{EvictBudget, EvictReport, NamespaceQuota, NamespaceStats, RecordVersion, Result, kv::retention as ttl};

use super::{Connection, State, row_key_parts};
use crate::engine::kv::retention::{LRU_PREFIX, QUOTA_PREFIX, TTL_PREFIX, VERSION_PREFIX};
use database_query::local::ReadWindow;

/// One exact user key plus the reserved metadata families a raw write moves.
fn raw_key_windows(key: &str) -> Vec<ReadWindow> {
    [key, &format!("{TTL_PREFIX}{key}"), &format!("{LRU_PREFIX}{key}"), &format!("{VERSION_PREFIX}{key}"), "__yydb/meta/lru_clock"]
        .into_iter()
        .map(|start| ReadWindow { start: start.to_owned(), end: Some(format!("{start}\0")) })
        .collect()
}

/// Widen a raw write when a namespace quota may evict other records.
fn add_quota_windows(windows: &mut Vec<ReadWindow>, metadata: &State, key: &str) {
    let Some(end) = Connection::prefix_upper_bound(QUOTA_PREFIX) else { return };
    for (meta_key, _) in metadata.records.range(QUOTA_PREFIX, Some(&end)) {
        let Some(namespace) = meta_key.strip_prefix(QUOTA_PREFIX) else { continue };
        if !key.starts_with(namespace) {
            continue;
        }
        let Some(upper) = Connection::prefix_upper_bound(namespace) else { continue };
        windows.push(ReadWindow { start: namespace.to_owned(), end: Some(upper.clone()) });
        for prefix in [TTL_PREFIX, LRU_PREFIX, VERSION_PREFIX] {
            windows.push(ReadWindow { start: format!("{prefix}{namespace}"), end: Some(format!("{prefix}{upper}")) });
        }
    }
}

impl Connection {
    /// Drop the unique-key cache of every table a raw record key can name.
    ///
    /// A raw write carries unencoded bytes, so the new unique values of a
    /// touched row cannot be folded into the index; the affected tables go cold
    /// and rebuild from the durable image on the next complete write, while
    /// every other table stays warm.
    fn invalidate_raw_keys(&self, keys: impl IntoIterator<Item = impl AsRef<str>>) {
        let tables: Vec<String> = keys.into_iter().filter_map(|key| row_key_parts(key.as_ref()).map(|(table, _)| table.to_owned())).collect();
        self.unique_index.invalidate_tables(&tables);
    }

    /// Insert or replace a raw byte record keyed by `key`.
    ///
    /// Inline row storage is **allowed** but **not recommended** for large
    /// payloads — prefer [`Self::put_chunk`] / [`Self::put_file_chunked`] into
    /// the unified `objects/` CAS (see `INLINE_BYTES_MAX`).
    ///
    /// This is the root auto-commit path: the write publishes on its own.
    /// Inside an explicit transaction use [`WriteTxn::put`](super::WriteTxn::put).
    pub fn put(&self, key: impl Into<String>, value: impl AsRef<[u8]>) -> Result<()> {
        let _guard = self.commit_lock.lock().unwrap_or_else(|p| p.into_inner());
        // Raw record writes can touch table rows without the constraint logic,
        // so the affected table's unique-key cache stops being authoritative
        // the moment one runs.
        let key = key.into();
        self.invalidate_raw_keys([key.clone()]);
        let windows = raw_key_windows(&key);
        self.mutate_narrowed_write(
            None,
            |metadata, _| {
                let mut windows = windows.clone();
                add_quota_windows(&mut windows, metadata, &key);
                Ok((Some(windows), ()))
            },
            |state, ()| ttl::put_record(&mut state.records, &key, value.as_ref()),
        )?;
        Ok(())
    }

    /// Store a record that expires after `ttl`.
    pub fn put_with_ttl(&self, key: impl Into<String>, value: impl AsRef<[u8]>, ttl: std::time::Duration) -> Result<RecordVersion> {
        let _guard = self.commit_lock.lock().unwrap_or_else(|p| p.into_inner());
        let key = key.into();
        self.invalidate_raw_keys([key.clone()]);
        let now = self.now();
        let version = std::cell::Cell::new(0);
        let windows = raw_key_windows(&key);
        self.mutate_narrowed_write(
            None,
            |metadata, _| {
                let mut windows = windows.clone();
                add_quota_windows(&mut windows, metadata, &key);
                Ok((Some(windows), ()))
            },
            |state, ()| {
                let next = ttl::put_with_ttl(&mut state.records, &key, value.as_ref(), ttl.as_millis() as u64, now)?;
                version.set(next);
                Ok(())
            },
        )?;
        Ok(version.get())
    }

    /// Configure quota limits for a namespace prefix such as `cache/response/`.
    pub fn set_namespace_quota(&self, namespace: &str, quota: NamespaceQuota) -> Result<()> {
        let _guard = self.commit_lock.lock().unwrap_or_else(|p| p.into_inner());
        let key = format!("{QUOTA_PREFIX}{namespace}");
        let windows = raw_key_windows(&key);
        self.mutate_narrowed_write(
            None,
            |_, _| Ok((Some(windows), ())),
            |state, ()| {
                ttl::set_namespace_quota(&mut state.records, namespace, quota);
                Ok(())
            },
        )?;
        Ok(())
    }

    /// Return byte and record usage for a namespace prefix.
    ///
    /// A pure read: it never takes the commit lock.
    pub fn namespace_stats(&self, namespace: &str) -> Result<NamespaceStats> {
        Ok(ttl::namespace_stats(&self.read_state()?.records, namespace))
    }

    /// Remove expired TTL records under `namespace_prefix` up to `budget`.
    pub fn evict_expired(&self, namespace_prefix: &str, budget: EvictBudget) -> Result<EvictReport> {
        let _guard = self.commit_lock.lock().unwrap_or_else(|p| p.into_inner());
        // TTL records live under reserved namespaces, not row keys. Only a
        // prefix that can overlap the row-key space can move a table row; then
        // the evicted keys are not enumerable up front, so the whole cache is
        // the honest scope.
        let row_prefix = database_formats::yy::row::ROW_PREFIX;
        if namespace_prefix.starts_with(row_prefix) || row_prefix.starts_with(namespace_prefix) {
            self.unique_index.invalidate_wholesale();
        }
        // Eviction is an operational sweep: it runs at the connection's
        // immediate clock, taken once so one sweep is one snapshot instant
        // . The sweep names every key it removes — the record itself
        // plus its deadline, LRU and version rows — so the publish is the same
        // root delta a narrowed write commits: the normal commit fence (change
        // index) covers the deletes, and a single-file image never republishes
        // the untouched record tree.
        let now = self.now();
        let plan = |_: &State, _: bool| {
            let upper = Self::prefix_upper_bound(namespace_prefix);
            let mut windows = [ttl::TTL_PREFIX, ttl::LRU_PREFIX, ttl::VERSION_PREFIX]
                .into_iter()
                .map(|meta| database_query::local::ReadWindow {
                    start: format!("{meta}{namespace_prefix}"),
                    end: upper.as_ref().map(|upper| format!("{meta}{upper}")),
                })
                .collect::<Vec<_>>();
            windows.push(database_query::local::ReadWindow { start: namespace_prefix.to_owned(), end: upper });
            Ok((Some(windows), ()))
        };
        let mut report = EvictReport::default();
        self.mutate_narrowed_write(None, plan, |state, ()| {
            report = ttl::evict_expired(&mut state.records, namespace_prefix, budget, now)?;
            Ok(())
        })?;
        Ok(report)
    }

    /// Fetch a raw byte record by key.
    ///
    /// This reaches the two leaves that hold the record and its expiry deadline
    /// instead of materializing every record in the image, so a point read
    /// stays flat as the database grows.
    pub fn get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        self.read_record_unlocked(key)
    }

    /// Commit a batch in one publish. `None` deletes the key.
    ///
    /// The batch names every row it writes, so the commit publishes only the
    /// journal delta. Operations on one root handle are serialized by the
    /// commit lock; transactions stage privately on their own handle.
    pub fn write_batch(&self, changes: &[(String, Option<Vec<u8>>)]) -> Result<()> {
        let _guard = self.commit_lock.lock().unwrap_or_else(|p| p.into_inner());
        self.invalidate_raw_keys(changes.iter().map(|(key, _)| key));
        let plan = |_: &State, _: bool| {
            let windows = changes
                .iter()
                .map(|(key, _)| database_query::local::ReadWindow { start: key.clone(), end: Some(format!("{key}\0")) })
                .collect();
            Ok((Some(windows), ()))
        };
        self.mutate_narrowed_write(None, plan, |state, ()| {
            for (key, value) in changes {
                match value {
                    Some(bytes) => {
                        state.records.insert(key.clone(), bytes.clone());
                    }
                    None => {
                        state.records.remove(key);
                    }
                }
            }
            Ok(())
        })?;
        Ok(())
    }

    /// Replace or delete a key only if its current bytes match `expected`.
    /// `None` as expected requires an absent key. Atomic on a shared connection.
    pub fn compare_exchange(&self, key: &str, expected: Option<&[u8]>, replacement: Option<&[u8]>) -> Result<bool> {
        let _guard = self.commit_lock.lock().unwrap_or_else(|p| p.into_inner());
        self.invalidate_raw_keys([key]);
        if self.get(key)?.as_deref() != expected {
            return Ok(false);
        }
        let changed = std::cell::Cell::new(false);
        self.mutate_narrowed_write(
            None,
            |_, _| Ok((Some(raw_key_windows(key)), ())),
            |state, ()| {
                if state.records.get(key).map(Vec::as_slice) != expected {
                    return Ok(());
                }
                match replacement {
                    Some(bytes) => {
                        state.records.insert(key.to_owned(), bytes.to_vec());
                    }
                    None => {
                        state.records.remove(key);
                    }
                }
                changed.set(true);
                Ok(())
            },
        )?;
        Ok(changed.get())
    }

    /// Scan keys in lexical order with an exclusive continuation key and a result limit.
    ///
    /// The walk is bounded by the prefix and by `limit`, so the first page costs
    /// one root-to-leaf path plus the leaves it covers instead of one map entry
    /// per record in the image. A pure read: it never takes the commit lock.
    pub fn scan_prefix(&self, prefix: &str, after: Option<&str>, limit: usize) -> Result<Vec<(String, Vec<u8>)>> {
        self.read_prefix_unlocked(prefix, after, limit)
    }
}
