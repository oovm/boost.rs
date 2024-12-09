//! Physical read-view audit (§17.6 storage wrap-up).
//!
//! The logical mirror a [`ReadView`] pins holds whole committed values: spill
//! chunk rows and embedded object rows are durable-side families the mirror
//! never carries, and every read path that reaches the mirror is therefore
//! fold-immune. These tests pin that invariant against the physical encodings
//! (spill headers, object blobs) and prove that WAL folding — budget-forced or
//! explicit — never exposes overwritten or truncated bytes to a pinned view.
//! They also pin the KV surface's round-trip contract: a point read or prefix
//! scan of a spilled record answers with the whole value, never the physical
//! chunk header, even while the mirror is cold.

use std::collections::BTreeMap;

use database_execution::engine::{Connection, ObjectKind, Value, bytes::object_reference};
use database_formats::yy::row::ROW_PREFIX;

/// Magic every spilled record's stored header starts with (mirrors the private
/// codec marker in `engine::storage::spill`; a logical value must never be
/// observed carrying it).
const SPILL_MAGIC: &[u8] = b"\x00YYSPILL\x01";
const SPILL_PREFIX: &str = "__yydb/v0/spill/";

fn temp_path(label: &str, extension: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("yydb-pinned-view-{}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(format!("main.{extension}"))
}

fn cleanup(path: &std::path::Path) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }
}

/// A pinned view survives budget-forced folds and explicit checkpoints: the
/// oversized row it pinned still reads back whole, and the view keeps seeing
/// its own version of rows later commits moved.
#[test]
fn a_pinned_view_reads_whole_spilled_values_through_folds() {
    let path = temp_path("view-spill", "yydb");
    let conn = Connection::open(&path).unwrap();
    conn.ensure_schema("table Doc { @@id: i64, body: utf8 }").unwrap();
    let big: String = (0..6_000).map(|index| (b'a' + (index % 26) as u8) as char).collect();
    conn.execute_vos_write(&format!(r#"Doc.insert({{ id: 1, body: "{big}" }})"#)).unwrap();
    conn.execute_vos_write(r#"Doc.insert({ id: 2, body: "before" })"#).unwrap();

    let view = conn.read_view().unwrap();
    // Every later commit folds the journal synchronously, and explicit
    // checkpoints rewrite the main file under the pinned view.
    conn.set_wal_budget(1);
    for index in 0..120 {
        conn.execute_sql_write(&format!("UPDATE Doc SET body = 'moved-{index}' WHERE id = 2"), &[]).unwrap();
    }
    conn.checkpoint().unwrap();
    for index in 120..240 {
        conn.execute_sql_write(&format!("UPDATE Doc SET body = 'moved-{index}' WHERE id = 2"), &[]).unwrap();
    }
    conn.checkpoint().unwrap();

    let rows = view.query_vos_with_params("Doc.all().collect()", &BTreeMap::new()).unwrap();
    let body = rows
        .iter()
        .find(|row| matches!(row.get("id"), Some(Value::I64(1))))
        .and_then(|row| row.get("body"))
        .and_then(|value| match value {
            Value::Text(text) => Some(text.clone()),
            _ => None,
        })
        .expect("the pinned view still sees row 1");
    assert_eq!(body, big, "a folded spill must not surface as a header or a truncation");
    let before = rows
        .iter()
        .find(|row| matches!(row.get("id"), Some(Value::I64(2))))
        .and_then(|row| row.get("body"))
        .and_then(|value| match value {
            Value::Text(text) => Some(text.as_str()),
            _ => None,
        });
    assert_eq!(before, Some("before"), "later commits stay invisible to the pinned view");

    // The raw record path of the view answers the whole encoded row, never a
    // spill header.
    let raw = view.get(&format!("{ROW_PREFIX}Doc/1")).unwrap().expect("row 1 is in the view");
    assert!(!raw.starts_with(SPILL_MAGIC), "a view point read must not return a spill header");
    cleanup(&path);
}

/// KV round trip: a spilled record read through the point path answers with
/// the whole value even while the mirror is cold (after an explicit
/// checkpoint), and a prefix scan never surfaces chunk rows.
#[test]
fn kv_reads_reassemble_spilled_records_with_a_cold_mirror() {
    let path = temp_path("kv-spill", "yydb");
    let conn = Connection::open(&path).unwrap();
    let big = vec![7_u8; 5_000];
    conn.put("cache/big", &big).unwrap();
    conn.put("cache/small", b"tiny").unwrap();
    // The checkpoint rewrites metadata without advancing the commit sequence
    // and drops the mirror, so the reads below take the physical point path.
    conn.checkpoint().unwrap();

    let got = conn.get("cache/big").unwrap().expect("the record exists");
    assert_eq!(got, big, "a cold-mirror point read must reassemble the spilled value");

    let scanned = conn.scan_prefix("cache/", None, 10).unwrap();
    let names: Vec<&str> = scanned.iter().map(|(key, _)| key.as_str()).collect();
    assert!(!names.iter().any(|key| key.starts_with(SPILL_PREFIX)), "a scan must not surface chunk rows: {names:?}");
    assert_eq!(scanned.iter().find(|(key, _)| key == "cache/big").map(|(_, value)| value.as_slice()), Some(&big[..]));
    assert_eq!(scanned.iter().find(|(key, _)| key == "cache/small").map(|(_, value)| value.as_slice()), Some(&b"tiny"[..]));
    cleanup(&path);
}

/// `.yydx` objects directory lazy reads: a pinned view resolves its oversized
/// `bytes` payload from the content-addressed blob tree after budget-forced
/// folds, with the hot cache evicted so the read genuinely reaches the disk.
#[test]
fn a_pinned_view_resolves_object_payloads_through_folds() {
    let path = temp_path("yydx-object", "yydx");
    let conn = Connection::open_yydx(&path).unwrap();
    conn.ensure_schema("table Bin { @@id: i64, data: bytes }").unwrap();
    let payload: Vec<u8> = (0..4_000).map(|index| (index % 251) as u8).collect();
    let named = BTreeMap::from([("data".to_owned(), Value::Bytes(payload.clone()))]);
    conn.execute_vos_write_with_params("Bin.insert({ id: 1, data: $data })", &named).unwrap();

    let view = conn.read_view().unwrap();
    conn.set_wal_budget(1);
    let small = vec![1_u8; 16];
    let named = BTreeMap::from([("data".to_owned(), Value::Bytes(small))]);
    for index in 0..80 {
        conn.execute_vos_write_with_params(&format!("Bin.insert({{ id: {}, data: $data }})", index + 10), &named).unwrap();
    }
    conn.checkpoint().unwrap();

    // Force the resolver to fault the payload from the blob tree instead of
    // the in-process hot set: this is the only disk path a pinned view takes.
    let reference = object_reference(ObjectKind::Blob, &payload);
    assert!(conn.objects().path_for(&reference).exists(), "the committed payload lives in the blob tree");
    conn.objects().evict_object(&reference).unwrap();

    let rows = view.query_vos_with_params("Bin.all().collect()", &BTreeMap::new()).unwrap();
    let data = rows
        .iter()
        .find(|row| matches!(row.get("id"), Some(Value::I64(1))))
        .and_then(|row| row.get("data"))
        .and_then(|value| match value {
            Value::Bytes(bytes) => Some(bytes.clone()),
            _ => None,
        })
        .expect("the pinned view still sees row 1");
    assert_eq!(data, payload, "a folded main image must not corrupt the object payload a view resolves");
    drop(view);
    cleanup(&path);
}
