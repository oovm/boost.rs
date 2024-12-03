//! §17.2 身份 + 序号收口：数据库身份稳定、视图结果自带版本戳、
//! 宿主侧「旧序号不覆盖新序号」的缓存判定示例。
//!
//! 已知上游缺口（不改变本文件的序号断言语义）：
//! 1. 存储层当前对所有新建库写入同一持久 `database_id`，跨库身份区分
//!    要等存储层改为每库唯一 id，故此处只断言同一库的身份稳定性。
//! 2. 引擎的读视图按创建时序号打戳，但行读取跟随耐久镜像；「视图钉住
//!    行版本」属 execution 侧待收口项，此处不断言行级快照。

use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    sync::Arc,
};

use database_embed::{EmbedDb, ViewedRows};
use serde_json::{Map as JsonMap, Value as JsonValue, json};

const SCHEMA: &str = "table Counter { @@id: i64, name: utf8, v: i64 }";

fn temp_db(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("yydb-versioned-{name}-{}.yydx", std::process::id()));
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

fn bump(db: &EmbedDb, v: i64) {
    db.execute(&format!("Counter::update({{ id: 1, v: {v} }})"), &params(vec![])).unwrap();
}

fn read_v(rows: &[JsonValue], id: i64) -> Option<i64> {
    rows.iter()
        .find(|row| row.get("id").and_then(JsonValue::as_i64) == Some(id))
        .and_then(|row| row.get("v"))
        .and_then(JsonValue::as_i64)
}

#[test]
fn identity_is_stable_across_calls_views_and_reopen() {
    let path = temp_db("identity");
    let db = EmbedDb::open_shared(&path).unwrap();
    db.ensure_schema(SCHEMA).unwrap();
    let first = db.identity();
    assert_ne!(first, [0u8; 16], "a real database carries a persisted identity");
    assert_eq!(db.identity(), first, "identity is stable across calls");

    // 同一次打开里，读视图继承同一个身份。
    let view = db.read().unwrap();
    assert_eq!(view.identity(), first);

    // 释放后重开同一文件：身份不变（缓存因此能识破换库）。
    drop(view);
    drop(db);
    let reopened = EmbedDb::open_shared(&path).unwrap();
    assert_eq!(reopened.identity(), first, "reopen keeps the durable identity");
}

#[test]
fn same_view_reads_keep_one_version_stamp() {
    let path = temp_db("same-view");
    let db = EmbedDb::open_shared(&path).unwrap();
    db.ensure_schema(SCHEMA).unwrap();
    db.execute("Counter.insert({ id: 1, name: \"x\", v: 0 })", &params(vec![])).unwrap();

    let view = db.read().unwrap();
    let first = view.query_versioned("Counter.all().collect()", &params(vec![])).unwrap();
    bump(&db, 42); // 视图之后的提交不改变视图钉住的版本戳。
    let second = view.query_versioned("Counter.all().collect()", &params(vec![])).unwrap();

    assert_eq!(first.identity, second.identity);
    assert_eq!(first.sequence, second.sequence, "one view is one version stamp for all its reads");
    assert_eq!(view.sequence(), first.sequence, "the bare sequence agrees with the stamped result");
}

#[test]
fn new_view_advances_after_other_commit() {
    let path = temp_db("advance");
    let db = EmbedDb::open_shared(&path).unwrap();
    db.ensure_schema(SCHEMA).unwrap();
    db.execute("Counter.insert({ id: 1, name: \"x\", v: 0 })", &params(vec![])).unwrap();

    let old_view = db.read().unwrap();
    let old = old_view.query_versioned("Counter.all().collect()", &params(vec![])).unwrap();

    // 他人（这里用显式事务模拟并发写者）提交后，新视图序号必须前进。
    let mut txn = db.begin_write().unwrap();
    txn.execute("Counter::update({ id: 1, v: 7 })", &params(vec![])).unwrap();
    let committed = txn.commit().unwrap();

    let fresh_view = db.read().unwrap();
    let fresh = fresh_view.query_versioned("Counter.all().collect()", &params(vec![])).unwrap();
    assert_eq!(fresh.identity, old.identity);
    assert!(fresh.sequence > old.sequence, "a new view after a commit carries a newer sequence");
    assert_eq!(fresh.sequence, committed, "the view pins the commit sequence it was taken after");
    assert_eq!(read_v(&fresh.rows, 1), Some(7));
    assert_eq!(old_view.sequence(), old.sequence, "the old view keeps its pinned sequence");
}

/// 宿主缓存的最小判定：身份相同才比较序号，旧序号不覆盖新序号。
fn publish(cache: &mut HashMap<[u8; 16], (u64, Vec<JsonValue>)>, result: ViewedRows) -> bool {
    match cache.get(&result.identity) {
        Some((cached, _)) if *cached >= result.sequence => false,
        _ => {
            cache.insert(result.identity, (result.sequence, result.rows));
            true
        }
    }
}

#[test]
fn host_cache_rejects_late_stale_results() {
    let path = temp_db("stale");
    let db = EmbedDb::open_shared(&path).unwrap();
    db.ensure_schema(SCHEMA).unwrap();
    db.execute("Counter.insert({ id: 1, name: \"x\", v: 0 })", &params(vec![])).unwrap();

    let old_view = db.read().unwrap();
    let stale = old_view.query_versioned("Counter.all().collect()", &params(vec![])).unwrap();
    bump(&db, 9);
    let fresh = db.read().unwrap().query_versioned("Counter.all().collect()", &params(vec![])).unwrap();
    assert!(fresh.sequence > stale.sequence, "the fresh view must be strictly newer");

    let mut cache: HashMap<[u8; 16], (u64, Vec<JsonValue>)> = HashMap::new();
    // 新结果先到（例如快路径），旧结果迟到（例如重试的慢请求）。
    let fresh_sequence = fresh.sequence;
    assert!(publish(&mut cache, fresh), "the newest result publishes");
    assert!(!publish(&mut cache, stale), "a late result with an older sequence must not overwrite");

    let (sequence, rows) = cache.get(&db.identity()).unwrap();
    assert_eq!(*sequence, fresh_sequence);
    assert_eq!(read_v(rows, 1), Some(9), "the cached rows stay the newer version");
}

#[test]
fn shared_handles_report_one_identity() {
    let path = temp_db("shared");
    let first = EmbedDb::open_shared(&path).unwrap();
    let second = EmbedDb::open_shared(&path).unwrap();
    assert!(Arc::ptr_eq(&first, &second), "open_shared hands out the same handle");
    assert_eq!(first.identity(), second.identity());
    first.ensure_schema(SCHEMA).unwrap();
    assert_eq!(second.read().unwrap().identity(), first.identity());
}
