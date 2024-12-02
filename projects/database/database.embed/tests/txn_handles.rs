//! §17.6 WP1 退出门：事务归句柄、读视图钉版本、协调器并行准备与冲突识别。
//!
//! 覆盖设计合同的硬证据（真实 `.yydx` 文件库落盘）：
//!
//! 1. A 暂存、B 读不到、A 回滚后 B 仍读不到（私有暂存不跨句柄）。
//! 2. 两笔事务写不同主键，两笔都提交成功（没有全库提交围栏）。
//! 3. 两笔事务写同一主键，后提交者拿到 `TransactionConflict`。
//! 4. 写偏斜：A 读 x 写 y、B 读 y 写 x，交错执行后必须有一笔被拒。
//! 5. 句柄可移动；丢弃句柄即回收未提交的私有变更。
//! 6. 读视图返回提交序号，提交后序号前进，旧视图序号不变。
//! 7. 保存点：回滚只撤销保存点之后的写。

use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Barrier},
    thread,
};

use database_embed::{EmbedDb, EmbedError};
use serde_json::{Map as JsonMap, Value as JsonValue, json};

const SCHEMA: &str = "table Counter { @@id: i64, name: utf8, v: i64 }";

fn temp_db(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("yydb-txn-{name}-{}.yydx", std::process::id()));
    let _ = fs::remove_file(&path);
    let _ = fs::remove_dir_all(path.parent().unwrap().join(format!("{}-objects", path.file_stem().unwrap().to_string_lossy())));
    path
}

fn params(entries: Vec<(&str, JsonValue)>) -> JsonMap<String, JsonValue> {
    let mut map = JsonMap::new();
    for (key, value) in entries {
        map.insert(key.to_owned(), value);
    }
    map
}

fn read_value(db: &EmbedDb, id: i64) -> Option<i64> {
    let rows = db.query("Counter.first(c => c.id == $id)", &params(vec![("id", json!(id))])).unwrap();
    rows.first().and_then(|row| row.get("v")).and_then(JsonValue::as_i64)
}

#[test]
fn staged_write_is_private_until_commit() {
    let path = temp_db("private");
    let db = EmbedDb::open_shared(&path).unwrap();
    db.ensure_schema(SCHEMA).unwrap();
    db.execute("Counter.insert({ id: 1, name: \"x\", v: 0 })", &params(vec![])).unwrap();

    let mut txn = db.begin_write().unwrap();
    txn.execute("Counter::update({ id: 1, v: 41 })", &params(vec![])).unwrap();

    // 另一个句柄（同库共享连接）读不到暂存写。
    assert_eq!(read_value(&db, 1), Some(0), "a staged write must not reach readers");

    // 事务内自读可见自己的写。
    let seen = txn.query("Counter.first(c => c.id == $id)", &params(vec![("id", json!(1))])).unwrap();
    assert_eq!(seen.first().and_then(|row| row.get("v")).and_then(JsonValue::as_i64), Some(41), "the handle sees its own write");

    txn.rollback();
    assert_eq!(read_value(&db, 1), Some(0), "rollback discards the private change");
}

#[test]
fn disjoint_transactions_both_commit() {
    let path = temp_db("disjoint");
    let db = EmbedDb::open_shared(&path).unwrap();
    db.ensure_schema(SCHEMA).unwrap();
    db.execute("Counter.insert({ id: 1, name: \"a\", v: 0 })", &params(vec![])).unwrap();
    db.execute("Counter.insert({ id: 2, name: \"b\", v: 0 })", &params(vec![])).unwrap();

    // 两笔事务并行准备，写不同主键：两笔都必须成功。
    let barrier = Arc::new(Barrier::new(2));
    let db1 = Arc::clone(&db);
    let b1 = Arc::clone(&barrier);
    let first = thread::spawn(move || {
        let mut txn = db1.begin_write().unwrap();
        txn.execute("Counter::update({ id: 1, v: 10 })", &params(vec![])).unwrap();
        b1.wait();
        txn.commit().unwrap();
    });
    let db2 = Arc::clone(&db);
    let b2 = Arc::clone(&barrier);
    let second = thread::spawn(move || {
        let mut txn = db2.begin_write().unwrap();
        txn.execute("Counter::update({ id: 2, v: 20 })", &params(vec![])).unwrap();
        b2.wait();
        txn.commit().unwrap();
    });
    first.join().unwrap();
    second.join().unwrap();

    assert_eq!(read_value(&db, 1), Some(10));
    assert_eq!(read_value(&db, 2), Some(20), "the second disjoint commit must not be fenced");
}

#[test]
fn same_key_transactions_conflict() {
    let path = temp_db("conflict");
    let db = EmbedDb::open_shared(&path).unwrap();
    db.ensure_schema(SCHEMA).unwrap();
    db.execute("Counter.insert({ id: 1, name: \"x\", v: 0 })", &params(vec![])).unwrap();

    let mut first = db.begin_write().unwrap();
    let mut second = db.begin_write().unwrap();
    first.execute("Counter::update({ id: 1, v: 1 })", &params(vec![])).unwrap();
    second.execute("Counter::update({ id: 1, v: 2 })", &params(vec![])).unwrap();
    first.commit().unwrap();

    let error = second.commit().expect_err("same-key writer must conflict");
    assert!(matches!(error, EmbedError::Database(database_types::Error::TransactionConflict { .. })), "got {error:?}");
    assert_eq!(read_value(&db, 1), Some(1), "the loser publishes nothing");
}

#[test]
fn write_skew_is_rejected() {
    let path = temp_db("skew");
    let db = EmbedDb::open_shared(&path).unwrap();
    db.ensure_schema(SCHEMA).unwrap();
    db.execute("Counter.insert({ id: 1, name: \"x\", v: 0 })", &params(vec![])).unwrap();
    db.execute("Counter.insert({ id: 2, name: \"y\", v: 0 })", &params(vec![])).unwrap();

    // 经典写偏斜：A 读 x 写 y，B 读 y 写 x。B 先提交后，A 的读依赖
    // （x 的逻辑范围）已被 B 的写改动，A 必须被协调器拒绝。
    let mut a = db.begin_write().unwrap();
    let mut b = db.begin_write().unwrap();
    a.query("Counter.first(c => c.id == $id)", &params(vec![("id", json!(1))])).unwrap();
    b.query("Counter.first(c => c.id == $id)", &params(vec![("id", json!(2))])).unwrap();
    a.execute("Counter::update({ id: 2, v: 1 })", &params(vec![])).unwrap();
    b.execute("Counter::update({ id: 1, v: 1 })", &params(vec![])).unwrap();
    b.commit().unwrap();

    let error = a.commit().expect_err("write skew must be rejected");
    assert!(matches!(error, EmbedError::Database(database_types::Error::TransactionConflict { .. })), "got {error:?}");
}

#[test]
fn dropped_handle_recovers_private_state() {
    let path = temp_db("drop");
    let db = EmbedDb::open_shared(&path).unwrap();
    db.ensure_schema(SCHEMA).unwrap();
    db.execute("Counter.insert({ id: 1, name: \"x\", v: 0 })", &params(vec![])).unwrap();

    // 句柄移到其它线程并被丢弃（未 commit 未 rollback），私有变更必须作废。
    let holder = db.begin_write().unwrap();
    thread::spawn(move || {
        let mut txn = holder;
        txn.execute("Counter::update({ id: 1, v: 99 })", &params(vec![])).unwrap();
        drop(txn);
    })
    .join()
    .unwrap();
    assert_eq!(read_value(&db, 1), Some(0), "a dropped handle discards its staged write");

    // 丢弃后协调器仍可正常提交新事务。
    let mut retry = db.begin_write().unwrap();
    retry.execute("Counter::update({ id: 1, v: 7 })", &params(vec![])).unwrap();
    retry.commit().unwrap();
    assert_eq!(read_value(&db, 1), Some(7));
}

#[test]
fn read_view_pins_sequence() {
    let path = temp_db("view");
    let db = EmbedDb::open_shared(&path).unwrap();
    db.ensure_schema(SCHEMA).unwrap();
    db.execute("Counter.insert({ id: 1, name: \"x\", v: 0 })", &params(vec![])).unwrap();

    let view = db.read().unwrap();
    let pinned = view.sequence();
    assert!(pinned > 0, "a committed view carries its commit sequence");

    // 视图之后又有提交：旧视图的序号身份保持不变，宿主据此拒绝迟到旧值。
    let mut txn = db.begin_write().unwrap();
    txn.execute("Counter::update({ id: 1, v: 5 })", &params(vec![])).unwrap();
    let after = txn.commit().unwrap();
    assert!(after > pinned, "commit advances the sequence");
    assert_eq!(view.sequence(), pinned, "the view keeps the version it was taken at");
}

#[test]
fn read_view_pinned_image_is_stable_across_commits() {
    let path = temp_db("view-pin");
    let db = EmbedDb::open_shared(&path).unwrap();
    db.ensure_schema(SCHEMA).unwrap();
    db.execute("Counter.insert({ id: 1, name: \"x\", v: 0 })", &params(vec![])).unwrap();
    db.execute("Counter.insert({ id: 2, name: \"y\", v: 0 })", &params(vec![])).unwrap();

    // 长命读视图：钉住创建时刻的已提交图像。
    let view = db.read().unwrap();
    let pinned = view.sequence();
    assert_eq!(
        view.query("Counter.first(c => c.id == $id)", &params(vec![("id", json!(1))]))
            .unwrap()
            .first()
            .and_then(|row| row.get("v"))
            .and_then(JsonValue::as_i64),
        Some(0),
        "the view reads the value committed before it opened"
    );

    // 多次提交（事务与非事务路径）之后，视图内所有读仍停在钉住的图像上。
    for next in 1..=3 {
        let mut txn = db.begin_write().unwrap();
        txn.execute(format!("Counter::update({{ id: 1, v: {next} }})").as_str(), &params(vec![])).unwrap();
        txn.commit().unwrap();
    }
    db.execute("Counter::update({ id: 2, v: 99 })", &params(vec![])).unwrap();

    assert_eq!(
        view.query("Counter.first(c => c.id == $id)", &params(vec![("id", json!(1))]))
            .unwrap()
            .first()
            .and_then(|row| row.get("v"))
            .and_then(JsonValue::as_i64),
        Some(0),
        "later commits must stay invisible to the pinned view"
    );
    assert_eq!(
        view.query("Counter.all().collect()", &params(vec![]))
            .unwrap()
            .iter()
            .filter_map(|row| row.get("v").and_then(JsonValue::as_i64))
            .sum::<i64>(),
        0,
        "a full scan through the view also stays on the pinned image"
    );
    assert_eq!(view.sequence(), pinned, "the pinned sequence never moves with later commits");

    // 新开的视图看到最新提交。
    let fresh = db.read().unwrap();
    assert!(fresh.sequence() > pinned);
    assert_eq!(
        fresh.query("Counter.first(c => c.id == $id)", &params(vec![("id", json!(1))]))
            .unwrap()
            .first()
            .and_then(|row| row.get("v"))
            .and_then(JsonValue::as_i64),
        Some(3),
        "a view opened after the commits sees the newest image"
    );
}

#[test]
fn savepoints_rollback_inside_handle() {
    let path = temp_db("savepoint");
    let db = EmbedDb::open_shared(&path).unwrap();
    db.ensure_schema(SCHEMA).unwrap();
    db.execute("Counter.insert({ id: 1, name: \"x\", v: 0 })", &params(vec![])).unwrap();
    db.execute("Counter.insert({ id: 2, name: \"y\", v: 0 })", &params(vec![])).unwrap();
    db.execute("Counter.insert({ id: 3, name: \"z\", v: 0 })", &params(vec![])).unwrap();

    let mut txn = db.begin_write().unwrap();
    txn.execute("Counter::update({ id: 1, v: 1 })", &params(vec![])).unwrap();
    txn.savepoint("keep").unwrap();
    txn.execute("Counter::update({ id: 2, v: 2 })", &params(vec![])).unwrap();
    txn.rollback_to_savepoint("keep").unwrap();

    // The savepoint restore rewinds the transaction's overlay in place: it no
    // longer marks the transaction wholesale, so a second transaction on a
    // disjoint key still commits while the first handle stays open.
    let mut other = db.begin_write().unwrap();
    other.execute("Counter::update({ id: 3, v: 3 })", &params(vec![])).unwrap();
    other.commit().unwrap();

    txn.commit().unwrap();

    assert_eq!(read_value(&db, 1), Some(1), "writes before the savepoint survive");
    assert_eq!(read_value(&db, 2), Some(0), "writes after the savepoint are undone");
    assert_eq!(read_value(&db, 3), Some(3), "the disjoint transaction committed alongside the rolled-back one");
}

#[test]
fn transaction_closure_commits_and_conflicts_surface() {
    let path = temp_db("closure");
    let db = EmbedDb::open_shared(&path).unwrap();
    db.ensure_schema(SCHEMA).unwrap();
    db.execute("Counter.insert({ id: 1, name: \"x\", v: 0 })", &params(vec![])).unwrap();

    // 闭包事务：成功路径一次提交。
    let out = db
        .transaction(|txn| {
            txn.execute("Counter::update({ id: 1, v: 3 })", &params(vec![]))?;
            Ok(42)
        })
        .unwrap();
    assert_eq!(out, 42);
    assert_eq!(read_value(&db, 1), Some(3));

    // 闭包出错即回滚，期间写全部作废。
    let failed = db
        .transaction(|txn| {
            txn.execute("Counter::update({ id: 1, v: 9 })", &params(vec![]))?;
            Err::<(), _>(EmbedError::UnsupportedJson("boom".into()))
        })
        .unwrap_err();
    assert!(matches!(failed, EmbedError::UnsupportedJson(_)));
    assert_eq!(read_value(&db, 1), Some(3), "the failed body's write is discarded");
}
