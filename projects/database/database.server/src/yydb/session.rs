//! 线服务与执行后端之间的会话端口。
//!
//! 线服务只负责帧收发、鉴权门与权限门;命令语义由 [`ServeBackend`] 的实现拥有。
//! 嵌入式引擎由 `database.execution::engine::Connection` 直接实现本 trait,
//! 分片节点(如 YYDS)提供基于 `KeyValueExecutor` 的实现,两者共用同一套 wire 服务,
//! 不各自复制 serve 循环或鉴权状态机。

use std::{collections::BTreeMap, net::TcpStream};

use database_execution::engine::{Connection, PlanOutcome};
use database_formats::yy::row::{NamedFieldLayout, NamedValueLayout, ValueLayout};
use database_protocol_yy::{WireNamedDirectory, WireNamedField, WireNamedLayout, WireNamedVariant, WireValueLayout};
use database_query::local::{PreparedStatement, QueryRow};
use database_types::{Error, Result, SchemaVersion, Value};
use database_udf::HostMicroDefinition;
use schema_types::TypeContractKind;

use super::host_wire::TcpWireHostAdapter;

/// 一条连接背后的执行后端。
///
/// 除 `Info` / schema / KV 五条基础命令外,其余方法默认以
/// [`Error::Unsupported`] 拒绝,由具备该能力的后端覆盖。
#[allow(unused_variables)]
pub trait ServeBackend: Send {
    /// `Info` 回复正文。
    fn info(&self) -> Result<Vec<u8>>;

    /// 当前发布的 schema。
    fn schema(&self) -> Result<Option<SchemaVersion>>;

    /// 把 schema 收敛到目标文档;`version` 是客户端声明的版本。
    fn ensure_schema(&self, version: u32, document: &str) -> Result<()>;

    /// 按 DDL 语句选择的策略发布一次 schema 迁移。
    ///
    /// `renames_json` 是 N-API 同形的重命名条目 JSON 数组；`mode` 是
    /// `database.protocol.yy` 的迁移模式 wire 值。
    fn migrate_schema(&self, version: u32, document: &str, renames_json: &str, mode: u8) -> Result<()> {
        let _ = (version, document, renames_json, mode);
        Err(Error::Unsupported("this backend does not serve schema migrations"))
    }

    /// 收敛延后迁移遗留行，返回本次升级行数。
    fn compact_schemas(&self, budget: u32) -> Result<u32> {
        let _ = budget;
        Err(Error::Unsupported("this backend does not serve schema compaction"))
    }

    /// 读一个 key。
    fn kv_get(&self, key: &str) -> Result<Option<Vec<u8>>>;

    /// 写一个 key。
    fn kv_put(&self, key: String, value: Vec<u8>) -> Result<()>;

    /// 注册会话级宿主微函数。
    fn register_host_micro(&self, definition: HostMicroDefinition) -> Result<()> {
        Err(Error::Unsupported("this backend does not serve host micro registration"))
    }

    /// 调用已注册的标量 UDF。
    fn call_scalar_version(&self, name: &str, version: u32, args: &[Value]) -> Result<Value> {
        Err(Error::Unsupported("this backend does not serve scalar UDF calls"))
    }

    /// 预编译一段查询源。
    fn prepare(&self, source: &str) -> Result<PreparedStatement> {
        Err(Error::Unsupported("this backend does not serve prepared statements"))
    }

    /// 当前运行目录的具名 wire 投影。
    ///
    /// `Some` 表示本后端的 schema 声明了 `class` / `structure` / `unite` /
    /// `enums` / `flags`，prepared 结果必须按具名投影发送；`None` 保持普通行集。
    /// 判定只来自运行目录，不看结果值或字段名。
    fn wire_named_directory(&self) -> Result<Option<WireNamedDirectory>> {
        Ok(None)
    }

    /// 执行已预编译的语句。
    fn query_prepared(&self, statement: &PreparedStatement, params: &BTreeMap<String, Value>) -> Result<Vec<QueryRow>> {
        Err(Error::Unsupported("this backend does not serve prepared statements"))
    }

    /// 执行已预编译的写语句(INSERT / UPDATE / DELETE 或 VOS 写程序)。
    ///
    /// 与 [`Self::query_prepared`] 分开,避免把写计划送进只驱动读管线的路径。
    fn execute_prepared(&self, statement: &PreparedStatement, params: &BTreeMap<String, Value>) -> Result<Vec<QueryRow>> {
        Err(Error::Unsupported("this backend does not serve prepared writes"))
    }

    /// 打开显式事务。
    fn begin(&self) -> Result<()> {
        Err(Error::Unsupported("this backend does not serve transactions"))
    }

    /// 提交显式事务。
    fn commit(&self) -> Result<()> {
        Err(Error::Unsupported("this backend does not serve transactions"))
    }

    /// 回滚显式事务。
    fn rollback(&self) -> Result<()> {
        Err(Error::Unsupported("this backend does not serve transactions"))
    }

    /// 建立保存点。
    fn savepoint(&self, name: &str) -> Result<()> {
        Err(Error::Unsupported("this backend does not serve savepoints"))
    }

    /// 回滚到保存点。
    fn rollback_to_savepoint(&self, name: &str) -> Result<()> {
        Err(Error::Unsupported("this backend does not serve savepoints"))
    }

    /// 释放保存点。
    fn release_savepoint(&self, name: &str) -> Result<()> {
        Err(Error::Unsupported("this backend does not serve savepoints"))
    }

    /// 把连接的传输层交给后端,供 `MicroHostInvoke` 反向调用宿主微函数。
    fn attach_transport(&self, stream: &TcpStream) -> Result<()> {
        Ok(())
    }

    /// 运行时性能快照(JSON),供 `PerfReport` 持续改进路径采集卡点。
    fn perf_report(&self) -> Result<String> {
        Err(Error::Unsupported("this backend does not serve perf reports"))
    }

    /// 显式关闭会话：回滚未提交事务并释放会话持有的写租约。
    ///
    /// 线服务在回复 `SessionCloseOk` 后关闭连接；本方法保证释放不依赖
    /// 后端对象的析构时机,后继会话可以立即取得同一租约。
    fn close(&self) -> Result<()> {
        Ok(())
    }
}

/// 为新连接建立执行后端。
pub trait BackendFactory: Send + Sync {
    /// 为一条新连接打开后端;`peer_is_loopback` 供实现决定开发态资源。
    fn open(&self, peer_is_loopback: bool) -> Box<dyn ServeBackend>;
}

/// Parse the rename entries accepted by the N-API layer into a durable map.
fn parse_rename_map(json: &str) -> Result<database_execution::engine::catalog::RenameMap> {
    use database_execution::engine::catalog::{FieldPath, RenameMap};
    let mut renames = RenameMap::default();
    if json.trim().is_empty() || json.trim() == "null" || json.trim() == "[]" {
        return Ok(renames);
    }
    let entries = data_text_json::data::parse_data(json).map_err(|_| Error::Schema { message: "renames payload is not valid JSON".into() })?;
    let data_model::DataValue::Array(entries) = entries
    else {
        return Err(Error::Schema { message: "renames payload is not valid JSON".into() });
    };
    for entry in &entries {
        let object = entry.as_object().ok_or_else(|| Error::Schema { message: "rename entry must be an object".into() })?;
        if let (Some(from), Some(to)) = (
            object.get("from_type").and_then(data_model::DataValue::as_str),
            object.get("to_type").and_then(data_model::DataValue::as_str),
        ) {
            renames.types.insert(from.to_owned(), to.to_owned());
        }
        else if let (Some(type_name), Some(from_field), Some(to_field)) = (
            object.get("type").and_then(data_model::DataValue::as_str),
            object.get("from_field").and_then(data_model::DataValue::as_str),
            object.get("to_field").and_then(data_model::DataValue::as_str),
        ) {
            renames
                .fields
                .insert(FieldPath { type_name: type_name.to_owned(), field_name: from_field.to_owned() }, to_field.to_owned());
        }
        else {
            return Err(Error::Schema { message: "rename entry must have {from_type,to_type} or {type,from_field,to_field}".into() });
        }
    }
    Ok(renames)
}

/// One wire session over the embedded engine .
///
/// The session owns its statement caches, UDF registry and host adapter, and
/// it is the only place the explicit transaction lives: `BEGIN` takes a
/// [`WriteTxn`] handle into the session slot, `COMMIT` / `ROLLBACK` consume
/// it, and statements route through the handle while it is open. There is no
/// connection-level transaction slot — concurrent sessions prepare and commit
/// through the shared coordinator without blocking each other's reads.
pub struct EngineSession {
    conn: Connection,
    txn: std::sync::Mutex<Option<database_execution::engine::WriteTxn>>,
}

impl EngineSession {
    /// Wrap a fresh engine session handle.
    pub fn new(conn: Connection) -> Self {
        Self { conn, txn: std::sync::Mutex::new(None) }
    }

    /// Access the underlying engine connection (tests and host escape hatch).
    pub fn connection(&self) -> &Connection {
        &self.conn
    }
}

impl ServeBackend for EngineSession {
    fn info(&self) -> Result<Vec<u8>> {
        let path = self.conn.path().map(|path| path.display().to_string()).unwrap_or_else(|| "<memory>".to_owned());
        let schema_line = match self.conn.schema()? {
            Some(schema) => format!("schema.version={}", schema.version),
            None => "schema.version=".to_owned(),
        };
        let text = format!(
            "path={path}\n{schema_line}\nrecords={}\njournal_mode={}\n",
            self.conn.record_count()?,
            self.conn.journal_mode().as_str()
        );
        Ok(text.into_bytes())
    }

    fn schema(&self) -> Result<Option<SchemaVersion>> {
        self.conn.schema()
    }

    fn ensure_schema(&self, _version: u32, document: &str) -> Result<()> {
        self.conn.ensure_schema(document)
    }

    fn migrate_schema(&self, _version: u32, document: &str, renames_json: &str, mode: u8) -> Result<()> {
        let renames = parse_rename_map(renames_json)?;
        let mode = match mode {
            database_protocol_yy::MIGRATION_MODE_REWRITE => database_execution::engine::MigrationMode::Rewrite,
            database_protocol_yy::MIGRATION_MODE_METADATA_ONLY => database_execution::engine::MigrationMode::MetadataOnly,
            database_protocol_yy::MIGRATION_MODE_DEFERRED => database_execution::engine::MigrationMode::Deferred,
            database_protocol_yy::MIGRATION_MODE_REBUILD_ONLY => database_execution::engine::MigrationMode::RebuildOnly,
            other => return Err(Error::Schema { message: format!("unknown schema migration mode `{other}`") }),
        };
        self.conn.migrate_schema_with_mode(document, &renames, mode)
    }

    fn compact_schemas(&self, budget: u32) -> Result<u32> {
        self.conn.compact_schemas(budget as usize).map(|count| u32::try_from(count).unwrap_or(u32::MAX))
    }

    fn kv_get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        let mut slot = self.txn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(txn) = slot.as_mut() {
            return txn.get(key);
        }
        drop(slot);
        self.conn.get(key)
    }

    fn kv_put(&self, key: String, value: Vec<u8>) -> Result<()> {
        let mut slot = self.txn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(txn) = slot.as_mut() {
            return txn.put(key, value);
        }
        drop(slot);
        self.conn.put(key, value)
    }

    fn register_host_micro(&self, definition: HostMicroDefinition) -> Result<()> {
        self.conn.register_host_micro(definition)
    }

    fn call_scalar_version(&self, name: &str, version: u32, args: &[Value]) -> Result<Value> {
        self.conn.call_scalar_version(name, version, args)
    }

    fn prepare(&self, source: &str) -> Result<PreparedStatement> {
        let slot = self.txn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(txn) = slot.as_ref() {
            return txn.prepare_vos(source);
        }
        drop(slot);
        self.conn.prepare_vos(source)
    }

    fn wire_named_directory(&self) -> Result<Option<WireNamedDirectory>> {
        let Some(contract) = self.conn.resolved_contract()? else {
            return Ok(None);
        };
        named_wire_directory(&contract)
    }

    fn query_prepared(&self, statement: &PreparedStatement, params: &BTreeMap<String, Value>) -> Result<Vec<QueryRow>> {
        let mut slot = self.txn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(txn) = slot.as_mut() {
            return txn.query_prepared(statement, params);
        }
        drop(slot);
        self.conn.query_prepared(statement, params)
    }

    fn execute_prepared(&self, statement: &PreparedStatement, params: &BTreeMap<String, Value>) -> Result<Vec<QueryRow>> {
        let values = database_query::local::bind_named(statement, params)?;
        let mut slot = self.txn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let outcome = match slot.as_mut() {
            Some(txn) => txn.execute_plan(statement, &values)?,
            None => {
                drop(slot);
                self.conn.execute_plan(statement, &values)?
            }
        };
        match outcome {
            PlanOutcome::Affected(_) => Ok(Vec::new()),
            PlanOutcome::Rows(rows) => Ok(rows),
        }
    }

    fn begin(&self) -> Result<()> {
        let mut slot = self.txn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if slot.is_some() {
            return Err(Error::Schema { message: "transaction already open".into() });
        }
        *slot = Some(self.conn.begin_write()?);
        Ok(())
    }

    fn commit(&self) -> Result<()> {
        let txn = self.txn.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take();
        match txn {
            Some(txn) => {
                txn.commit()?;
                Ok(())
            }
            None => Err(Error::Schema { message: "no open transaction".into() }),
        }
    }

    fn rollback(&self) -> Result<()> {
        let txn = self.txn.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take();
        match txn {
            Some(txn) => {
                txn.rollback();
                Ok(())
            }
            None => Err(Error::Schema { message: "no open transaction".into() }),
        }
    }

    fn savepoint(&self, name: &str) -> Result<()> {
        let mut slot = self.txn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        match slot.as_mut() {
            Some(txn) => txn.savepoint(name),
            None => Err(Error::Schema { message: "no open transaction".into() }),
        }
    }

    fn rollback_to_savepoint(&self, name: &str) -> Result<()> {
        let mut slot = self.txn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        match slot.as_mut() {
            Some(txn) => txn.rollback_to_savepoint(name),
            None => Err(Error::Schema { message: "no open transaction".into() }),
        }
    }

    fn release_savepoint(&self, name: &str) -> Result<()> {
        let mut slot = self.txn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        match slot.as_mut() {
            Some(txn) => txn.release_savepoint(name),
            None => Err(Error::Schema { message: "no open transaction".into() }),
        }
    }

    fn attach_transport(&self, stream: &TcpStream) -> Result<()> {
        let cloned = stream.try_clone().map_err(Error::Io)?;
        self.conn.set_host_adapter(std::sync::Arc::new(TcpWireHostAdapter::new(cloned)));
        Ok(())
    }

    fn close(&self) -> Result<()> {
        // An open transaction must not outlive the session: dropping the
        // handle recovers the private state, and an unconsumed handle is
        // discarded the same way.
        let txn = self.txn.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take();
        drop(txn);
        Ok(())
    }
}

/// 从运行目录构造 prepared 结果的具名 wire 投影。
///
/// 只有 schema 真的声明了具名类型时才返回 `Some`；`enums` / `flags` 本身是具名
/// 数值，不产生具名记录声明，但同样要求走具名投影，避免以后给它们加线编码时
/// 还要改判定。
fn named_wire_directory(contract: &schema_types::ResolvedContract) -> Result<Option<WireNamedDirectory>> {
    let declares_named = contract.types.iter().any(|item| {
        matches!(
            item.kind,
            TypeContractKind::Class
                | TypeContractKind::Structure
                | TypeContractKind::Unite
                | TypeContractKind::Enums
                | TypeContractKind::Flags
        )
    });
    if !declares_named {
        return Ok(None);
    }
    let stored = database_execution::engine::catalog::row_schema_directory(contract)?;
    let mut columns = BTreeMap::new();
    for item in contract.types.iter().filter(|item| item.kind == TypeContractKind::Table) {
        for field in &item.fields {
            let Some(layout) = stored.column(&field.canonical_name) else {
                continue;
            };
            if matches!(layout, ValueLayout::Dynamic) {
                continue;
            }
            columns.insert(field.canonical_name.clone(), wire_layout(layout));
        }
    }
    let mut declarations = BTreeMap::new();
    for item in &contract.types {
        let Some(declaration) = stored.named(item.type_id) else {
            continue;
        };
        declarations.insert(item.type_id, wire_declaration(declaration));
    }
    Ok(Some(WireNamedDirectory::new(columns, declarations)))
}

fn wire_layout(layout: &ValueLayout) -> WireValueLayout {
    match layout {
        ValueLayout::Dynamic => WireValueLayout::Dynamic,
        ValueLayout::List(inner) => WireValueLayout::List(Box::new(wire_layout(inner))),
        ValueLayout::Named(schema_id) => WireValueLayout::Named(*schema_id),
    }
}

fn wire_declaration(declaration: &NamedValueLayout) -> WireNamedLayout {
    match declaration {
        NamedValueLayout::Class { schema_id, fields } => WireNamedLayout::Class { schema_id: *schema_id, fields: wire_fields(fields) },
        NamedValueLayout::Structure { schema_id, revision, fields } => {
            WireNamedLayout::Structure { schema_id: *schema_id, revision: *revision, fields: wire_fields(fields) }
        }
        NamedValueLayout::Unite { schema_id, revision, variants } => WireNamedLayout::Unite {
            schema_id: *schema_id,
            revision: *revision,
            variants: variants
                .iter()
                .map(|variant| WireNamedVariant { discriminant: variant.discriminant, fields: wire_fields(&variant.fields) })
                .collect(),
        },
    }
}

fn wire_fields(fields: &[NamedFieldLayout]) -> Vec<WireNamedField> {
    fields.iter().map(|field| WireNamedField { name: field.name.clone(), ty: wire_layout(&field.ty) }).collect()
}
