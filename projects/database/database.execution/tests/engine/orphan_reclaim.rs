//! Compaction is snapshot-safe (§17.6 storage wrap-up).
//!
//! The orphan reference closure is the union over the current image and every
//! image a live handle pins. These tests pin the three shapes the audit
//! required: a pinned read view's lazily resolved blob survives compaction
//! while the same blob is reclaimed once the view drops; two views of
//! different generations protect exactly their own union; and an open
//! transaction's pinned base protects its references until the handle is
//! consumed. The in-flight tier (§17.6 B2) extends the same contract to
//! staged writes: a `put_chunk` whose row has not committed yet survives the
//! sweep, is promoted when the row lands, and becomes collectable again via
//! promotion + orphaning, explicit release, or the window backstop. No sleeps
//! or clocks: every step is a deterministic API call.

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

/// d) A staged `put_chunk` survives reclamation until its row commits (§17.6
/// B2): the object exists before any image references it, so the in-flight
/// registration — not the snapshot closure — must protect it. Once the row
/// lands, a sweep promotes the registration to the image closure, and
/// orphaning the row makes the blob collectable again.
#[test]
fn a_staged_put_chunk_survives_reclaim_until_its_row_commits() {
    let path = temp_path("inflight-put-chunk");
    let conn = Connection::open_yydx(&path).unwrap();
    conn.ensure_schema("table Bin { @@id: i64, data: bytes }").unwrap();
    let staged = payload(71, 4_000);
    let reference = conn.put_chunk(ObjectKind::Blob, &staged).unwrap();
    // Force every later read onto the durable blob, so a sweep that deleted
    // the file cannot be masked by the hot cache.
    conn.objects().evict_object(&reference).unwrap();

    let report = conn.compact_yydx().unwrap();
    assert_eq!(report.orphans_reclaimed, 0, "an in-flight put_chunk must not be reclaimed before its row commits");
    assert!(conn.objects().path_for(&reference).exists(), "the staged blob survives the sweep");
    let bytes = conn.objects().get_object(&reference).unwrap();
    assert_eq!(bytes.as_ref(), &staged[..], "the staged payload still reads back from disk");

    // The row lands and reads back through the staged reference.
    insert_bin(&conn, 1, &staged);
    let rows = conn.query_vos_with_params("Bin.all().filter(r => r.id == 1).collect()", &BTreeMap::new()).unwrap();
    match rows.first().and_then(|row| row.get("data")) {
        Some(Value::Bytes(bytes)) => assert_eq!(bytes, &staged, "the committed row resolves the staged payload"),
        other => panic!("the committed row lost the staged payload: {other:?}"),
    }

    // A sweep while the row references the object promotes the registration;
    // orphaning the row then makes the blob a collectable orphan again, so
    // in-flight protection never turns into a permanent leak.
    let report = conn.compact_yydx().unwrap();
    assert_eq!(report.orphans_reclaimed, 0, "the committed row's blob stays referenced");
    conn.execute_sql_write("UPDATE Bin SET data = ? WHERE id = 1", &[Value::Bytes(payload(3, 16))]).unwrap();
    let report = conn.compact_yydx().unwrap();
    assert_eq!(report.orphans_reclaimed, 1, "a promoted registration must not outlive the image reference");
    assert!(!conn.objects().path_for(&reference).exists());
    drop(conn);
    cleanup(&path);
}

/// e) The host's abandon path: releasing the in-flight registration makes an
/// unreferenced staged blob collectable on the next sweep.
#[test]
fn an_abandoned_chunk_is_reclaimable_after_explicit_release() {
    let path = temp_path("inflight-release");
    let conn = Connection::open_yydx(&path).unwrap();
    conn.ensure_schema("table Bin { @@id: i64, data: bytes }").unwrap();
    let abandoned = payload(83, 4_000);
    let reference = conn.put_chunk(ObjectKind::Blob, &abandoned).unwrap();

    let report = conn.compact_yydx().unwrap();
    assert_eq!(report.orphans_reclaimed, 0, "the staged write is protected before any release");

    conn.release_chunk(&reference).unwrap();
    let report = conn.compact_yydx().unwrap();
    assert_eq!(report.orphans_reclaimed, 1, "a released registration no longer protects the blob");
    assert!(!conn.objects().path_for(&reference).exists());
    drop(conn);
    cleanup(&path);
}

/// f) The window backstop: an abandoned registration that is never released
/// stops protecting its blob once the window elapses, so a long-lived handle
/// cannot leak unreferenced objects permanently. No sleeps: the window is set
/// to zero and the next sweep expires it deterministically.
#[test]
fn the_inflight_window_backstops_unreleased_abandons() {
    let path = temp_path("inflight-window");
    let conn = Connection::open_yydx(&path).unwrap();
    conn.ensure_schema("table Bin { @@id: i64, data: bytes }").unwrap();
    let blob = payload(97, 4_000);
    let reference = conn.put_chunk(ObjectKind::Blob, &blob).unwrap();
    assert_eq!(conn.objects().inflight_count(), 1, "the staged write carries one registration");

    conn.objects().set_inflight_window_for_test(0);
    let report = conn.compact_yydx().unwrap();
    assert_eq!(report.orphans_reclaimed, 1, "an expired registration stops protecting the blob");
    assert!(!conn.objects().path_for(&reference).exists());
    assert_eq!(conn.objects().inflight_count(), 0, "the sweep retired the expired registration");
    drop(conn);
    cleanup(&path);
}

/// g) The same contract on a single-file `.yydb` image, where the hazard is
/// the catalog entry going with the sweep instead of a blob file.
#[test]
fn a_staged_put_chunk_survives_reclaim_in_a_single_file_image() {
    let dir = std::env::temp_dir().join(format!("yydb-orphan-reclaim-{}-inflight-yydb", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("main.yydb");
    let conn = Connection::open(&path).unwrap();
    conn.ensure_schema("table Bin { @@id: i64, data: bytes }").unwrap();
    let staged = payload(103, 4_000);
    let reference = conn.put_chunk(ObjectKind::Blob, &staged).unwrap();
    conn.objects().evict_object(&reference).unwrap();

    let orphans = conn.scan_orphans("").unwrap();
    assert!(orphans.iter().all(|object| object.hash != reference.hash), "the staged object is not an orphan");
    let report = conn.reclaim_orphans(&orphans).unwrap();
    assert_eq!(report.reclaimed_objects, 0);
    assert!(conn.scan_orphans("").unwrap().iter().all(|object| object.hash != reference.hash), "the staged payload survives the sweep");
    let bytes = conn.objects().get_object(&reference).unwrap();
    assert_eq!(bytes.as_ref(), &staged[..], "the staged payload still reads back");

    // The row lands; the committed value resolves through the staged object.
    insert_bin(&conn, 1, &staged);
    let rows = conn.query_vos_with_params("Bin.all().filter(r => r.id == 1).collect()", &BTreeMap::new()).unwrap();
    match rows.first().and_then(|row| row.get("data")) {
        Some(Value::Bytes(bytes)) => assert_eq!(bytes, &staged, "the committed row resolves the staged payload"),
        other => panic!("the committed row lost the staged payload: {other:?}"),
    }

    // A sweep while the row references the object promotes the registration;
    // orphaning the row then makes the blob a collectable orphan again, so
    // in-flight protection never turns into a permanent leak.
    let report = conn.reclaim_orphans(&conn.scan_orphans("").unwrap()).unwrap();
    assert_eq!(report.reclaimed_objects, 0, "the committed row's object stays referenced");
    conn.execute_sql_write("UPDATE Bin SET data = ? WHERE id = 1", &[Value::Bytes(payload(3, 16))]).unwrap();
    let orphans = conn.scan_orphans("").unwrap();
    let report = conn.reclaim_orphans(&orphans).unwrap();
    assert_eq!(report.reclaimed_objects, 1, "a promoted registration must not outlive the image reference");
    assert!(conn.objects().get_object(&reference).is_err(), "the orphaned payload is gone from every tier");
    drop(conn);
    cleanup(&path);
}
