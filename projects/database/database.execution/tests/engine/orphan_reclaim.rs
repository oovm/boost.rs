//! Compaction is snapshot-safe (§17.6 storage wrap-up).
//!
//! The orphan reference closure is the union over the current image and every
//! image a live handle pins. These tests pin the three shapes the audit
//! required: a pinned read view's lazily resolved blob survives compaction
//! while the same blob is reclaimed once the view drops; two views of
//! different generations protect exactly their own union; and an open
//! transaction's pinned base protects its references until the handle is
//! consumed. No sleeps or clocks: every step is a deterministic API call.

use std::collections::BTreeMap;

use database_execution::engine::{Connection, ObjectKind, Value, bytes::object_reference};

fn temp_path(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("yydb-orphan-reclaim-{}-{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("main.yydx")
}

fn cleanup(path: &std::path::Path) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }
}

fn payload(seed: u8, len: usize) -> Vec<u8> {
    (0..len).map(|index| (seed as usize + index) % 251).map(|byte| byte as u8).collect()
}

fn insert_bin(conn: &Connection, id: i64, data: &[u8]) {
    let named = BTreeMap::from([("data".to_owned(), Value::Bytes(data.to_vec()))]);
    conn.execute_vos_write_with_params(&format!("Bin.insert({{ id: {id}, data: $data }})"), &named).unwrap();
}

/// a) A pinned view's blob survives compaction; the same blob is reclaimed
/// once the view drops.
#[test]
fn a_pinned_views_blob_survives_compaction_until_the_view_drops() {
    let path = temp_path("view-pin");
    let conn = Connection::open_yydx(&path).unwrap();
    conn.ensure_schema("table Bin { @@id: i64, data: bytes }").unwrap();
    let big = payload(7, 4_000);
    insert_bin(&conn, 1, &big);

    let view = conn.read_view().unwrap();
    // Orphan the blob in the current image: the row now carries a small value.
    insert_bin(&conn, 2, &payload(9, 16));
    conn.execute_sql_write("UPDATE Bin SET data = ? WHERE id = 1", &[Value::Bytes(payload(3, 16))]).unwrap();

    let reference = object_reference(ObjectKind::Blob, &big);
    assert!(conn.objects().path_for(&reference).exists(), "the committed payload lives in the blob tree");

    // Compaction under a live view: the view's lazy disk path must stay open.
    let report = conn.compact_yydx().unwrap();
    assert_eq!(report.orphans_reclaimed, 0, "a blob only a pinned view references must not be reclaimed");
    conn.objects().evict_object(&reference).unwrap();
    let rows = view.query_vos_with_params("Bin.all().filter(r => r.id == 1).collect()", &BTreeMap::new()).unwrap();
    match rows.first().and_then(|row| row.get("data")) {
        Some(Value::Bytes(bytes)) => assert_eq!(bytes, &big, "the pinned view must still resolve its payload from disk"),
        other => panic!("the pinned view lost its payload: {other:?}"),
    }

    // Without the view, the same blob is a true orphan and goes.
    drop(view);
    let report = conn.compact_yydx().unwrap();
    assert_eq!(report.orphans_reclaimed, 1, "the unreferenced blob must be reclaimed once no snapshot pins it");
    assert!(!conn.objects().path_for(&reference).exists(), "the blob file is gone");
    drop(conn);
    cleanup(&path);
}

/// b) Two views of different generations protect exactly their union: each
/// generation's blob survives until its own view drops.
#[test]
fn multiple_generations_protect_their_reference_union() {
    let path = temp_path("generation-union");
    let conn = Connection::open_yydx(&path).unwrap();
    conn.ensure_schema("table Bin { @@id: i64, data: bytes }").unwrap();
    let first = payload(11, 4_000);
    let second = payload(29, 4_000);
    insert_bin(&conn, 1, &first);
    let view1 = conn.read_view().unwrap();
    conn.execute_sql_write("UPDATE Bin SET data = ? WHERE id = 1", &[Value::Bytes(second.clone())]).unwrap();
    let view2 = conn.read_view().unwrap();
    conn.execute_sql_write("UPDATE Bin SET data = ? WHERE id = 1", &[Value::Bytes(payload(41, 16))]).unwrap();

    let first_ref = object_reference(ObjectKind::Blob, &first);
    let second_ref = object_reference(ObjectKind::Blob, &second);
    conn.objects().evict_object(&first_ref).unwrap();
    conn.objects().evict_object(&second_ref).unwrap();

    // Both generations are live: neither blob may go.
    let report = conn.compact_yydx().unwrap();
    assert_eq!(report.orphans_reclaimed, 0, "the union of live generations must be preserved");
    for (view, expected) in [(&view1, &first), (&view2, &second)] {
        let rows = view.query_vos_with_params("Bin.all().filter(r => r.id == 1).collect()", &BTreeMap::new()).unwrap();
        match rows.first().and_then(|row| row.get("data")) {
            Some(Value::Bytes(bytes)) => assert_eq!(bytes, expected, "each generation resolves its own payload"),
            other => panic!("a generation lost its payload: {other:?}"),
        }
    }

    // Dropping only the older view frees exactly the older blob.
    drop(view1);
    let report = conn.compact_yydx().unwrap();
    assert_eq!(report.orphans_reclaimed, 1, "the generation no longer pinned is reclaimed");
    assert!(!conn.objects().path_for(&first_ref).exists());
    assert!(conn.objects().path_for(&second_ref).exists(), "the live generation's blob stays");

    // Dropping the last view frees the rest.
    drop(view2);
    let report = conn.compact_yydx().unwrap();
    assert_eq!(report.orphans_reclaimed, 1);
    assert!(!conn.objects().path_for(&second_ref).exists());
    drop(conn);
    cleanup(&path);
}

/// c) An open transaction's pinned base protects its references until the
/// handle is consumed.
#[test]
fn an_open_transaction_base_protects_its_references() {
    let path = temp_path("txn-base");
    let conn = Connection::open_yydx(&path).unwrap();
    conn.ensure_schema("table Bin { @@id: i64, data: bytes }").unwrap();
    let big = payload(53, 4_000);
    insert_bin(&conn, 1, &big);

    let mut txn = conn.begin_write().unwrap();
    // Another session orphans the blob while the transaction is open.
    let writer = conn.session();
    writer.execute_sql_write("UPDATE Bin SET data = ? WHERE id = 1", &[Value::Bytes(payload(61, 16))]).unwrap();

    let reference = object_reference(ObjectKind::Blob, &big);
    conn.objects().evict_object(&reference).unwrap();
    let report = conn.compact_yydx().unwrap();
    assert_eq!(report.orphans_reclaimed, 0, "the transaction's pinned base must keep its payload");

    // The transaction still reads its own base image.
    let rows = txn.query_vos_with_params("Bin.all().filter(r => r.id == 1).collect()", &BTreeMap::new()).unwrap();
    match rows.first().and_then(|row| row.get("data")) {
        Some(Value::Bytes(bytes)) => assert_eq!(bytes, &big, "the open transaction resolves its base payload"),
        other => panic!("the transaction lost its base payload: {other:?}"),
    }

    // Consuming the handle releases the pin; the next compaction collects.
    txn.rollback();
    let report = conn.compact_yydx().unwrap();
    assert_eq!(report.orphans_reclaimed, 1, "a consumed handle no longer protects its base");
    assert!(!conn.objects().path_for(&reference).exists());
    drop(conn);
    cleanup(&path);
}
