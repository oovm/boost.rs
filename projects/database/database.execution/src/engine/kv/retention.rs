//! TTL metadata, namespace quota, and eviction helpers.
//!
//! Clock discipline (§17.2): every record-visibility decision in this module
//! takes its timestamp **explicitly** — there is no wall-clock fallback. A root
//! direct read passes the connection's immediate clock (the operation's own
//! instant is its snapshot); a pinned [`ReadView`](crate::engine::ReadView) or
//! [`WriteTxn`](crate::engine::WriteTxn) passes the clock it pinned at open, so
//! a record's expiry verdict never flips inside one snapshot: the view's content
//! is byte-stable across wall time, and a transaction sees the same visibility
//! for reads, staged writes and commit validation alike. Lease verification is
//! deliberately exempt — a lease is an operational lock, not a data snapshot,
//! and it always checks the live wall clock ([`super::lease`]).
//!
//! Single expiry authority: the deadline row under [`TTL_PREFIX`] is the **one**
//! fact a read surface consults, through [`is_expired_bytes`] (per key) or its
//! batch form [`expired_keys`] (per statement). Every read funnel — the KV point
//! read, the KV prefix scan, and the VOS/SQL query pipeline (which routes all
//! row access through one shared visibility view in `connection::query`) —
//! applies that same verdict, so the surfaces cannot disagree about whether a
//! record is visible at an instant. Surfaces deliberately outside the read
//! layer keep the physical image instead: the write executor addresses records
//! by key (an update over an expired row repairs bytes the read layer already
//! hides, and eviction is the operational sweep that retires them), and
//! [`namespace_stats`] reports durable usage, not snapshot visibility.

use std::collections::BTreeSet;

use database_types::{Error, EvictBudget, EvictReport, EvictionPolicy, NamespaceQuota, NamespaceStats, RecordVersion, Result};

use super::lease::{read_u64_meta, write_u64_meta};
use crate::engine::connection::RecordSet;

pub(crate) const TTL_PREFIX: &str = "__yydb/ttl/";
/// Smallest key above every [`TTL_PREFIX`] deadline row.
pub(crate) const TTL_END: &str = "__yydb/ttl0";
pub(crate) const QUOTA_PREFIX: &str = "__yydb/quota/";
pub(crate) const LRU_PREFIX: &str = "__yydb/lru/";
pub(crate) const VERSION_PREFIX: &str = "__yydb/version/";

pub(crate) fn ttl_meta_key(key: &str) -> String {
    format!("{TTL_PREFIX}{key}")
}

fn lru_meta_key(key: &str) -> String {
    format!("{LRU_PREFIX}{key}")
}

fn version_meta_key(key: &str) -> String {
    format!("{VERSION_PREFIX}{key}")
}

fn quota_meta_key(namespace: &str) -> String {
    format!("{QUOTA_PREFIX}{namespace}")
}

pub(crate) fn is_reserved_key(key: &str) -> bool {
    key.starts_with("__yydb/")
}

fn encode_quota(quota: &NamespaceQuota) -> Vec<u8> {
    let mut out = Vec::with_capacity(17);
    out.extend(quota.max_bytes.to_le_bytes());
    out.extend(quota.max_records.to_le_bytes());
    out.push(match quota.eviction_policy {
        EvictionPolicy::Lru => 0,
        EvictionPolicy::TtlFirst => 1,
    });
    out
}

fn decode_quota(bytes: &[u8]) -> Result<NamespaceQuota> {
    if bytes.len() != 17 {
        return Err(Error::Corrupt("invalid namespace quota record"));
    }
    let max_bytes = u64::from_le_bytes(bytes[0..8].try_into().unwrap());
    let max_records = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
    let eviction_policy = match bytes[16] {
        0 => EvictionPolicy::Lru,
        1 => EvictionPolicy::TtlFirst,
        _ => return Err(Error::Corrupt("unknown eviction policy tag")),
    };
    Ok(NamespaceQuota { max_bytes, max_records, eviction_policy })
}

fn matching_namespace(records: &RecordSet, key: &str) -> Option<String> {
    records
        .keys()
        .into_iter()
        .filter(|meta| meta.starts_with(QUOTA_PREFIX))
        .filter_map(|meta| meta.strip_prefix(QUOTA_PREFIX).map(str::to_owned))
        .filter(|namespace| key.starts_with(namespace.as_str()))
        .max_by_key(|namespace| namespace.len())
}

pub(crate) fn namespace_stats(records: &RecordSet, namespace: &str) -> NamespaceStats {
    let mut stats = NamespaceStats::default();
    for (key, value) in records.iter() {
        if is_reserved_key(key) || !key.starts_with(namespace) {
            continue;
        }
        stats.records_used += 1;
        stats.bytes_used += value.len() as u64;
    }
    stats
}

pub(crate) fn set_namespace_quota(records: &mut RecordSet, namespace: &str, quota: NamespaceQuota) {
    records.insert(quota_meta_key(namespace), encode_quota(&quota));
}

fn read_namespace_quota(records: &RecordSet, namespace: &str) -> Option<NamespaceQuota> {
    records.get(&quota_meta_key(namespace)).map(|bytes| decode_quota(bytes)).transpose().ok().flatten()
}

fn touch_lru(records: &mut RecordSet, key: &str) {
    let seq = read_u64_meta(records, "__yydb/meta/lru_clock") + 1;
    write_u64_meta(records, "__yydb/meta/lru_clock", seq);
    records.insert(lru_meta_key(key), seq.to_le_bytes().to_vec());
}

fn bump_record_version(records: &mut RecordSet, key: &str) -> RecordVersion {
    let next = read_u64_meta(records, &version_meta_key(key)) + 1;
    write_u64_meta(records, &version_meta_key(key), next);
    next
}

fn remove_record(records: &mut RecordSet, key: &str) -> u64 {
    let bytes = records.remove(key).map(|value| value.len() as u64).unwrap_or(0);
    records.remove(&ttl_meta_key(key));
    records.remove(&lru_meta_key(key));
    records.remove(&version_meta_key(key));
    bytes
}

fn candidate_keys(records: &RecordSet, namespace: &str) -> Vec<String> {
    records.keys().into_iter().filter(|key| !is_reserved_key(key) && key.starts_with(namespace)).collect()
}

fn pick_victim(records: &RecordSet, namespace: &str, policy: EvictionPolicy) -> Option<String> {
    let keys = candidate_keys(records, namespace);
    match policy {
        EvictionPolicy::Lru => keys.into_iter().min_by_key(|key| {
            records
                .get(&lru_meta_key(key))
                .and_then(|bytes| if bytes.len() == 8 { Some(u64::from_le_bytes(bytes.as_slice().try_into().unwrap())) } else { None })
                .unwrap_or(0)
        }),
        EvictionPolicy::TtlFirst => keys.into_iter().min_by_key(|key| {
            records
                .get(&ttl_meta_key(key))
                .and_then(|bytes| if bytes.len() == 8 { Some(u64::from_le_bytes(bytes.as_slice().try_into().unwrap())) } else { None })
                .unwrap_or(u64::MAX)
        }),
    }
}

pub(crate) fn enforce_namespace_quota(records: &mut RecordSet, namespace: &str) -> Result<EvictReport> {
    let Some(quota) = read_namespace_quota(records, namespace)
    else {
        return Ok(EvictReport::default());
    };
    let mut report = EvictReport::default();
    while namespace_stats(records, namespace).records_used > quota.max_records
        || namespace_stats(records, namespace).bytes_used > quota.max_bytes
    {
        let victim =
            pick_victim(records, namespace, quota.eviction_policy).ok_or_else(|| Error::QuotaExceeded { namespace: namespace.to_owned() })?;
        report.evicted_bytes += remove_record(records, &victim);
        report.evicted_records += 1;
    }
    Ok(report)
}

pub(crate) fn put_with_ttl(records: &mut RecordSet, key: &str, value: &[u8], ttl_ms: u64, now: u64) -> Result<RecordVersion> {
    let expires_at = now + ttl_ms;
    records.insert(key.to_owned(), value.to_vec());
    records.insert(ttl_meta_key(key), expires_at.to_le_bytes().to_vec());
    touch_lru(records, key);
    let version = bump_record_version(records, key);
    if let Some(namespace) = matching_namespace(records, key) {
        enforce_namespace_quota(records, &namespace)?;
    }
    Ok(version)
}

pub(crate) fn put_record(records: &mut RecordSet, key: &str, value: &[u8]) -> Result<()> {
    records.insert(key.to_owned(), value.to_vec());
    touch_lru(records, key);
    if let Some(namespace) = matching_namespace(records, key) {
        enforce_namespace_quota(records, &namespace)?;
    }
    Ok(())
}

pub(crate) fn evict_expired(records: &mut RecordSet, namespace_prefix: &str, budget: EvictBudget, now: u64) -> Result<EvictReport> {
    let mut report = EvictReport::default();
    let keys = candidate_keys(records, namespace_prefix);
    for key in keys {
        if report.evicted_records as usize >= budget.max_records {
            break;
        }
        let expires_at = records
            .get(&ttl_meta_key(&key))
            .and_then(|bytes| if bytes.len() == 8 { Some(u64::from_le_bytes(bytes.as_slice().try_into().unwrap())) } else { None });
        if expires_at.is_some_and(|deadline| deadline <= now) {
            report.evicted_bytes += remove_record(records, &key);
            report.evicted_records += 1;
        }
    }
    Ok(report)
}

/// Whether `key`'s deadline row is already past at `now`.
///
/// `now` is the caller's snapshot clock, never a live wall reading: the same
/// key must answer identically for every read inside one view or transaction.
pub(crate) fn is_expired(records: &RecordSet, key: &str, now: u64) -> bool {
    is_expired_bytes(records.get(&ttl_meta_key(key)).map(Vec::as_slice), now)
}

/// Whether the stored deadline row for one record is already past at `now`.
///
/// The deadline row is the only input a narrowed point read has, so the two
/// read paths share this check instead of each decoding the deadline itself.
pub(crate) fn is_expired_bytes(deadline: Option<&[u8]>, now: u64) -> bool {
    deadline
        .and_then(|bytes| if bytes.len() == 8 { Some(u64::from_le_bytes(bytes.try_into().unwrap())) } else { None })
        .is_some_and(|deadline| deadline <= now)
}

/// Every record key whose deadline row is past at `now`, as one batch verdict.
///
/// The batch form of [`is_expired`]: it walks only the reserved deadline
/// namespace, so a record set that uses no TTL costs one tree seek and yields
/// the empty set. The query funnels derive their visibility view from exactly
/// this set, so a statement hides the same records a point read hides (§17.2).
/// A narrowed read only loads the deadline rows its windows cover, which is
/// precisely the key range the statement can reach.
pub(crate) fn expired_keys(records: &RecordSet, now: u64) -> BTreeSet<String> {
    let mut expired = BTreeSet::new();
    for (meta, deadline) in records.range(TTL_PREFIX, Some(TTL_END)) {
        if let Some(key) = meta.strip_prefix(TTL_PREFIX) {
            if is_expired_bytes(Some(deadline), now) {
                expired.insert(key.to_owned());
            }
        }
    }
    expired
}
