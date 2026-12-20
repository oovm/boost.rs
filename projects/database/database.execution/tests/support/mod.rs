//! 引擎测试共享夹具：JSON 进出的最小句柄包装。
//!
//! 产品 JSON 面归 `yydb` 门面；引擎测试在这里以最小包装直接走
//! `Connection` / `WriteTxn` / `ReadView`，打开归属走引擎的 `engine::open`
//! 登记表，保持与产品面同一套「一个路径一个持有者」语义。
//! 类型名与产品面有意区分（`Json*`），避免把夹具当成第二套门面。

#![allow(dead_code)]

use std::{
    collections::BTreeMap,
    path::Path,
    sync::Arc,
};

use database_execution::engine::{
    self,
    open::SharedReservation,
    Connection, QueryRow, ReadView, WriteTxn, catalog::RenameMap,
};
use database_types::{Error as DbError, Value, scalar};
use serde_json::{Map as JsonMap, Value as JsonValue, json};

pub use database_execution::engine::ReadProfile;

/// 夹具句柄的失败分类。
#[derive(Debug, boost_error::Error)]
pub enum JsonError {
    /// 底层引擎错误（schema、约束、IO、事务）。
    #[error("database error: {0}")]
    Database(#[from] DbError),
    /// 参数里的 JSON 形状超出了 VOS 绑定支持的范围。
    #[error("unsupported json value: {0}")]
    UnsupportedJson(String),
}

/// 夹具结果别名。
pub type Result<T = ()> = std::result::Result<T, JsonError>;

/// 进程内句柄包装：JSON 进出，打开归属由引擎登记表裁决。
pub struct JsonDb {
    conn: Connection,
    identity: [u8; 16],
    /// Keeps this handle's registry entry observable for its whole lifetime.
    _live: Arc<()>,
}

impl std::fmt::Debug for JsonDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JsonDb").finish_non_exhaustive()
    }
}

/// 根句柄与事务句柄共有的 JSON 读写入口。
pub trait JsonWrite {
    fn execute(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<()>;
    fn query(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<Vec<JsonValue>>;
    fn query_profiled(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<(Vec<JsonValue>, ReadProfile)>;
    fn as_root(&self) -> Option<&JsonDb> {
        None
    }
    fn begin_write(&self) -> Result<JsonTxn>;
}

impl JsonWrite for Arc<JsonDb> {
    fn execute(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<()> {
        JsonDb::execute(self, source, params)
    }

    fn query(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<Vec<JsonValue>> {
        JsonDb::query(self, source, params)
    }

    fn query_profiled(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<(Vec<JsonValue>, ReadProfile)> {
        JsonDb::query_profiled(self, source, params)
    }

    fn as_root(&self) -> Option<&JsonDb> {
        Some(self)
    }

    fn begin_write(&self) -> Result<JsonTxn> {
        JsonDb::begin_write(self)
    }
}

impl JsonDb {
    /// 打开（或创建）`path` 指向的 `.yydx` 主文件；同路径已打开时报 busy。
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let key = engine::open::canonical_key(path);
        let live = engine::open::reserve_exclusive(&key).map_err(JsonError::Database)?;
        match Connection::open_yydx(path)
            .map_err(JsonError::Database)
            .and_then(|conn| conn.database_id().map(|identity| (conn, identity)).map_err(JsonError::Database))
        {
            Ok((conn, identity)) => Ok(Self { conn, identity, _live: live }),
            Err(error) => {
                engine::open::release(&key);
                Err(error)
            }
        }
    }

    /// 打开（或复用）`path` 的进程内共享句柄。
    pub fn open_shared(path: impl AsRef<Path>) -> Result<Arc<Self>> {
        let path = path.as_ref();
        let key = engine::open::canonical_key(path);
        let live = match engine::open::reserve_shared::<JsonDb>(&key).map_err(JsonError::Database)? {
            SharedReservation::Reused(handle) => return Ok(handle),
            SharedReservation::Reserved(live) => live,
        };
        match Connection::open_yydx(path)
            .map_err(JsonError::Database)
            .and_then(|conn| conn.database_id().map(|identity| (conn, identity)).map_err(JsonError::Database))
        {
            Ok((conn, identity)) => {
                let db = Arc::new(Self { conn, identity, _live: live });
                engine::open::publish_shared(&key, &db);
                Ok(db)
            }
            Err(error) => {
                engine::open::release(&key);
                Err(error)
            }
        }
    }

    /// 打开一个私有内存库。
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let identity = conn.database_id()?;
        Ok(Self { conn, identity, _live: Arc::new(()) })
    }

    pub fn identity(&self) -> [u8; 16] {
        self.identity
    }

    pub fn ensure_schema(&self, document: &str) -> Result<()> {
        self.conn.ensure_schema(document)?;
        Ok(())
    }

    pub fn schema_document(&self) -> Result<Option<String>> {
        Ok(self.conn.schema()?.map(|schema| schema.document))
    }

    pub fn migrate_schema(&self, document: &str) -> Result<()> {
        self.conn.migrate_schema(document, &RenameMap::default())?;
        Ok(())
    }

    pub fn schema_version(&self) -> Result<Option<u32>> {
        Ok(self.conn.schema_version()?)
    }

    pub fn query(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<Vec<JsonValue>> {
        let named = bind(params)?;
        let rows: Vec<QueryRow> = self.conn.query_vos_with_params(source, &named)?;
        Ok(rows.iter().map(row_to_json).collect())
    }

    pub fn query_profiled(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<(Vec<JsonValue>, ReadProfile)> {
        let named = bind(params)?;
        let stmt = self.conn.prepare_vos(source)?;
        let mut values: Vec<Value> = Vec::with_capacity(stmt.parameters.len());
        for parameter in &stmt.parameters {
            let value = named.get(&parameter.name).ok_or_else(|| JsonError::UnsupportedJson(format!("缺少参数 `${}`", parameter.name)))?;
            values.push(value.clone());
        }
        if let Some(extra) = named.keys().find(|key| !stmt.parameters.iter().any(|parameter| parameter.name == **key)) {
            return Err(JsonError::UnsupportedJson(format!("多余参数 `${extra}`")));
        }
        let mut profile = ReadProfile::default();
        let rows = self.conn.query_prepared_ordered_profiled(&stmt, &values, &mut profile)?;
        Ok((rows.iter().map(row_to_json).collect(), profile))
    }

    pub fn execute(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<()> {
        let named = bind(params)?;
        self.conn.execute_vos_write_with_params(source, &named)?;
        Ok(())
    }

    pub fn read(&self) -> Result<JsonView> {
        Ok(JsonView { view: self.conn.read_view()?, identity: self.identity })
    }

    pub fn begin_write(&self) -> Result<JsonTxn> {
        Ok(JsonTxn { txn: std::cell::RefCell::new(self.conn.begin_write()?) })
    }

    /// 闭包式事务：多条写合并成一次提交；出错即回滚。
    pub fn transaction<T>(&self, body: impl FnOnce(&JsonTxn) -> Result<T>) -> Result<T> {
        let txn = self.begin_write()?;
        let output = match body(&txn) {
            Ok(value) => value,
            Err(error) => {
                txn.rollback();
                return Err(error);
            }
        };
        txn.commit()?;
        Ok(output)
    }

    pub fn put_raw(&self, key: &str, bytes: &[u8]) -> Result<()> {
        self.conn.put(key, bytes)?;
        Ok(())
    }

    pub fn put_with_ttl(&self, key: &str, bytes: &[u8], ttl: std::time::Duration) -> Result<()> {
        self.conn.put_with_ttl(key, bytes, ttl)?;
        Ok(())
    }

    pub fn get_raw(&self, key: &str) -> Result<Option<Vec<u8>>> {
        Ok(self.conn.get(key)?)
    }

    pub fn publish_stats(&self) -> Option<database_storage::local::PublishStats> {
        self.conn.publish_stats()
    }

    pub fn set_wal_budget(&self, bytes: u64) {
        self.conn.set_wal_budget(bytes);
    }

    pub fn read_view_count(&self) -> usize {
        self.conn.read_view_count()
    }

    pub fn oldest_read_sequence(&self) -> Option<u64> {
        self.conn.oldest_read_sequence()
    }

    pub fn set_read_view_budget(&self, max_distance: Option<u64>) {
        self.conn.set_read_view_budget(max_distance);
    }

    pub fn read_view_budget(&self) -> Option<u64> {
        self.conn.read_view_budget()
    }

    pub fn checkpoint(&self) -> Result {
        self.conn.checkpoint().map_err(JsonError::Database)
    }

    pub fn set_clock_for_test(&self, clock: impl Fn() -> u64 + Send + Sync + 'static) {
        self.conn.set_clock_for_test(clock);
    }

    pub fn wal_bytes(&self) -> u64 {
        self.conn.wal_bytes()
    }

    pub fn unique_index_stats(&self) -> (u64, u64) {
        let stats = self.conn.unique_index_stats();
        (stats.hits, stats.misses)
    }

    pub fn is_storage_frozen(&self) -> bool {
        self.conn.is_storage_frozen()
    }

    pub fn recover_storage(&self) -> Result<()> {
        self.conn.recover_storage()?;
        Ok(())
    }

    pub fn set_journal_mode(&self, mode: database_execution::engine::JournalMode) -> Result<()> {
        self.conn.set_journal_mode(mode)?;
        Ok(())
    }

    pub fn test_fail_next_publish_syncs(&self, count: usize) {
        self.conn.test_fail_next_publish_syncs(count);
    }

    pub fn test_set_publish_sync_delay(&self, ms: u64) {
        self.conn.test_set_publish_sync_delay(ms);
    }
}

impl JsonWrite for JsonDb {
    fn execute(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<()> {
        JsonDb::execute(self, source, params)
    }

    fn query(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<Vec<JsonValue>> {
        JsonDb::query(self, source, params)
    }

    fn query_profiled(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<(Vec<JsonValue>, ReadProfile)> {
        JsonDb::query_profiled(self, source, params)
    }

    fn as_root(&self) -> Option<&JsonDb> {
        Some(self)
    }

    fn begin_write(&self) -> Result<JsonTxn> {
        JsonDb::begin_write(self)
    }
}

/// 写事务句柄包装：JSON 进出，资源语义与引擎 `WriteTxn` 一致。
pub struct JsonTxn {
    txn: std::cell::RefCell<WriteTxn>,
}

impl JsonTxn {
    fn staging(&self) -> std::cell::RefMut<'_, WriteTxn> {
        self.txn.borrow_mut()
    }

    pub fn base_sequence(&self) -> u64 {
        self.txn.borrow().base_sequence()
    }

    pub fn query(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<Vec<JsonValue>> {
        let named = bind(params)?;
        let rows = self.staging().query_vos_with_params(source, &named)?;
        Ok(rows.iter().map(row_to_json).collect())
    }

    pub fn execute(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<()> {
        let named = bind(params)?;
        self.staging().execute_vos_write_with_params(source, &named)?;
        Ok(())
    }

    pub fn put_raw(&self, key: &str, bytes: &[u8]) -> Result<()> {
        self.staging().put(key, bytes)?;
        Ok(())
    }

    pub fn get_raw(&self, key: &str) -> Result<Option<Vec<u8>>> {
        Ok(self.staging().get(key)?)
    }

    pub fn savepoint(&self, name: &str) -> Result<()> {
        self.staging().savepoint(name)?;
        Ok(())
    }

    pub fn rollback_to_savepoint(&self, name: &str) -> Result<()> {
        self.staging().rollback_to_savepoint(name)?;
        Ok(())
    }

    pub fn release_savepoint(&self, name: &str) -> Result<()> {
        self.staging().release_savepoint(name)?;
        Ok(())
    }

    pub fn commit(self) -> Result<u64> {
        Ok(self.txn.into_inner().commit()?)
    }

    pub fn rollback(self) {
        self.txn.into_inner().rollback();
    }
}

impl JsonWrite for JsonTxn {
    fn execute(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<()> {
        self.staging().execute_vos_write_with_params(source, &bind(params)?)?;
        Ok(())
    }

    fn query(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<Vec<JsonValue>> {
        let named = bind(params)?;
        let rows = self.staging().query_vos_with_params(source, &named)?;
        Ok(rows.iter().map(row_to_json).collect())
    }

    fn query_profiled(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<(Vec<JsonValue>, ReadProfile)> {
        Ok((self.query(source, params)?, ReadProfile::default()))
    }

    fn begin_write(&self) -> Result<JsonTxn> {
        Err(JsonError::UnsupportedJson("a write transaction is already open on this handle".into()))
    }
}

/// 读视图包装：绑定一个已提交版本，JSON 进出。
pub struct JsonView {
    view: ReadView,
    identity: [u8; 16],
}

/// 一次视图查询的行数据，连同实际读取的数据库身份与提交序号。
pub struct ViewedRows {
    pub identity: [u8; 16],
    pub sequence: u64,
    pub rows: Vec<JsonValue>,
}

impl JsonView {
    pub fn sequence(&self) -> u64 {
        self.view.sequence()
    }

    pub fn identity(&self) -> [u8; 16] {
        self.identity
    }

    pub fn query_versioned(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<ViewedRows> {
        let rows = self.query(source, params)?;
        Ok(ViewedRows { identity: self.identity, sequence: self.sequence(), rows })
    }

    pub fn query(&self, source: &str, params: &JsonMap<String, JsonValue>) -> Result<Vec<JsonValue>> {
        let named = bind(params)?;
        let rows = self.view.query_vos_with_params(source, &named)?;
        Ok(rows.iter().map(row_to_json).collect())
    }

    pub fn get_raw(&self, key: &str) -> Result<Option<Vec<u8>>> {
        Ok(self.view.get(key)?)
    }
}

fn bind(params: &JsonMap<String, JsonValue>) -> Result<BTreeMap<String, Value>> {
    let mut named = BTreeMap::new();
    for (key, value) in params {
        named.insert(key.clone(), json_to_value(value)?);
    }
    Ok(named)
}

fn json_to_data(json: &JsonValue) -> data_model::DataValue {
    data_text_json::data::parse_data(&json.to_string()).expect("fixture JSON must parse")
}

fn data_to_json(value: &data_model::DataValue) -> JsonValue {
    let text = data_text_json::data::to_json_string(value).expect("tagged JSON must encode");
    serde_json::from_str(&text).expect("tagged JSON must decode")
}

/// JSON → VOS 绑定值。
pub fn json_to_value(json: &JsonValue) -> Result<Value> {
    if let Some(tagged) = scalar::tagged_value_from_json(&json_to_data(json)) {
        return tagged.map_err(|error| JsonError::UnsupportedJson(error.to_string()));
    }
    match json {
        JsonValue::Null => Ok(Value::Null),
        JsonValue::Bool(inner) => Ok(Value::Bool(*inner)),
        JsonValue::Number(inner) => {
            if let Some(int) = inner.as_i64() {
                return Ok(Value::I64(int));
            }
            if let Some(uint) = inner.as_u64() {
                return Ok(Value::U64(uint));
            }
            inner.as_f64().map(Value::F64).ok_or_else(|| JsonError::UnsupportedJson(inner.to_string()))
        }
        JsonValue::String(inner) => Ok(Value::Text(inner.clone())),
        JsonValue::Object(inner) if inner.contains_key(scalar::TAGGED_JSON_KEY) => {
            Err(JsonError::UnsupportedJson(format!("unknown tagged scalar: {inner:?}")))
        }
        JsonValue::Object(inner) => {
            let mut row = BTreeMap::new();
            for (key, value) in inner {
                row.insert(key.clone(), json_to_value(value)?);
            }
            Ok(Value::Row(row))
        }
        JsonValue::Array(items) => {
            let mut list = Vec::with_capacity(items.len());
            for item in items {
                list.push(json_to_value(item)?);
            }
            Ok(Value::List(list))
        }
    }
}

/// VOS 查询行 → JSON 行对象。
pub fn row_to_json(row: &QueryRow) -> JsonValue {
    let mut object = JsonMap::new();
    for (key, value) in row {
        object.insert(key.clone(), value_to_json(value));
    }
    JsonValue::Object(object)
}

/// 单个值 → JSON。
pub fn value_to_json(value: &Value) -> JsonValue {
    if let Some(tagged) = scalar::tagged_value_json(value) {
        return data_to_json(&tagged);
    }
    match value {
        Value::Null => JsonValue::Null,
        Value::Bool(inner) => JsonValue::Bool(*inner),
        Value::I64(inner) => json!(inner),
        Value::U64(inner) => json!(inner),
        Value::F64(inner) => json!(inner),
        Value::Text(inner) => JsonValue::String(inner.clone()),
        Value::Row(inner) => {
            let mut object = JsonMap::new();
            for (key, value) in inner {
                object.insert(key.clone(), value_to_json(value));
            }
            JsonValue::Object(object)
        }
        Value::List(items) => JsonValue::Array(items.iter().map(value_to_json).collect()),
        other => json!({ "$database": "unsupported", "kind": other.kind() }),
    }
}
