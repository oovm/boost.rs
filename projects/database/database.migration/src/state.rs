//! 断点状态：下一次运行从上次停下的位置继续。
//!
//! 状态只保存「每张表走到哪里」，不保存数据本身。写入是「临时文件 + 替换」，
//! 且所有写入都可重放（upsert），因此进程在任意批次之间被杀掉都不会损坏数据。

use std::{collections::BTreeMap, fs, path::Path};

use data_text_json::ast::{JsonArray, JsonField, JsonNumber, JsonObject, JsonString, JsonValueNode};

use crate::{Error, Row};

const FORMAT: u32 = 1;

/// 一张表当前所处的阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// 正在做首轮全量扫描。
    Full,
    /// 全量已完成，之后只按 `updated_at` 水位重放增量。
    Incremental,
}

/// 一张表的断点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableState {
    /// 当前阶段。
    pub phase: Phase,
    /// 全量开始时的源端时间，作为增量下界，保证全量期间的写入会被重放。
    pub watermark: String,
    /// keyset 游标：上一批最后一行的排序列取值，`None` 表示从头开始。
    pub cursor: Option<Row>,
    /// 本次生命周期内累计写入的目标行数。
    pub written: u64,
}

/// 一份完整的状态文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationState {
    /// 状态格式版本，未知版本直接拒绝。
    pub format: u32,
    /// 按表名索引的断点。
    pub tables: BTreeMap<String, TableState>,
}

impl Default for MigrationState {
    fn default() -> Self {
        Self { format: FORMAT, tables: BTreeMap::new() }
    }
}

fn state_error(message: impl Into<String>) -> Error {
    Error::State(message.into())
}

fn string_node(value: &str) -> JsonValueNode {
    JsonValueNode::String(JsonString { value: value.to_owned(), span: (0..0).into() })
}

fn number_node(value: u64) -> JsonValueNode {
    JsonValueNode::Number(JsonNumber::from_i128(i128::from(value)))
}

fn null_node() -> JsonValueNode {
    JsonValueNode::Null(data_text_json::ast::JsonNull { span: (0..0).into() })
}

fn object_node(fields: Vec<(String, JsonValueNode)>) -> JsonValueNode {
    JsonValueNode::Object(JsonObject {
        fields: fields
            .into_iter()
            .map(|(name, value)| JsonField {
                name: JsonString { value: name, span: (0..0).into() },
                value,
                span: (0..0).into(),
            })
            .collect(),
        span: (0..0).into(),
    })
}

fn phase_node(phase: Phase) -> JsonValueNode {
    string_node(match phase {
        Phase::Full => "full",
        Phase::Incremental => "incremental",
    })
}

fn cursor_node(cursor: &Option<Row>) -> JsonValueNode {
    match cursor {
        None => null_node(),
        Some(cells) => JsonValueNode::Array(JsonArray {
            elements: cells
                .iter()
                .map(|cell| match cell {
                    None => null_node(),
                    Some(text) => string_node(text),
                })
                .collect(),
            span: (0..0).into(),
        }),
    }
}

fn table_state_node(state: &TableState) -> JsonValueNode {
    object_node(vec![
        ("phase".to_owned(), phase_node(state.phase)),
        ("watermark".to_owned(), string_node(&state.watermark)),
        ("cursor".to_owned(), cursor_node(&state.cursor)),
        ("written".to_owned(), number_node(state.written)),
    ])
}

fn migration_state_node(state: &MigrationState) -> JsonValueNode {
    object_node(vec![
        ("format".to_owned(), number_node(u64::from(state.format))),
        (
            "tables".to_owned(),
            object_node(state.tables.iter().map(|(name, table)| (name.clone(), table_state_node(table))).collect()),
        ),
    ])
}

fn parse_u64(value: &JsonValueNode, field: &str) -> Result<u64, Error> {
    value.as_i128().and_then(|number| u64::try_from(number).ok()).ok_or_else(|| state_error(format!("`{field}` must be an unsigned integer")))
}

fn parse_phase(value: &JsonValueNode) -> Result<Phase, Error> {
    match value.as_str() {
        Some("full") => Ok(Phase::Full),
        Some("incremental") => Ok(Phase::Incremental),
        Some(other) => Err(state_error(format!("unknown phase `{other}`"))),
        None => Err(state_error("`phase` must be a string")),
    }
}

fn parse_cursor(value: &JsonValueNode) -> Result<Option<Row>, Error> {
    match value {
        JsonValueNode::Null(_) => Ok(None),
        JsonValueNode::Array(array) => array
            .elements
            .iter()
            .map(|cell| match cell {
                JsonValueNode::Null(_) => Ok(None),
                JsonValueNode::String(text) => Ok(Some(text.value.clone())),
                _ => Err(state_error("`cursor` entries must be strings or null")),
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        _ => Err(state_error("`cursor` must be an array or null")),
    }
}

fn table_state_from_node(value: &JsonValueNode) -> Result<TableState, Error> {
    let object = value.as_object().ok_or_else(|| state_error("table state must be an object"))?;
    let phase = parse_phase(object.get("phase").ok_or_else(|| state_error("table state is missing `phase`"))?)?;
    let watermark = object
        .get("watermark")
        .and_then(JsonValueNode::as_str)
        .ok_or_else(|| state_error("table state is missing `watermark`"))?
        .to_owned();
    let cursor = match object.get("cursor") {
        None => None,
        Some(value) => parse_cursor(value)?,
    };
    let written = parse_u64(object.get("written").ok_or_else(|| state_error("table state is missing `written`"))?, "written")?;
    Ok(TableState { phase, watermark, cursor, written })
}

fn migration_state_from_node(value: &JsonValueNode) -> Result<MigrationState, Error> {
    let object = value.as_object().ok_or_else(|| state_error("state file must be an object"))?;
    let format = u32::try_from(parse_u64(object.get("format").ok_or_else(|| state_error("state file is missing `format`"))?, "format")?)
        .map_err(|_| state_error("`format` must fit in u32"))?;
    let mut tables = BTreeMap::new();
    if let Some(value) = object.get("tables") {
        let tables_object = value.as_object().ok_or_else(|| state_error("`tables` must be an object"))?;
        for field in &tables_object.fields {
            tables.insert(field.name.value.clone(), table_state_from_node(&field.value)?);
        }
    }
    Ok(MigrationState { format, tables })
}

impl MigrationState {
    /// 读取状态；文件不存在时返回空状态。
    pub fn load(path: &Path) -> Result<Self, Error> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = fs::read_to_string(path).map_err(|error| Error::State(format!("read {}: {error}", path.display())))?;
        let value = data_text_json::parse(&text).map_err(|error| Error::State(format!("parse {}: {error}", path.display())))?;
        let state = migration_state_from_node(&value).map_err(|error| Error::State(format!("parse {}: {error}", path.display())))?;
        if state.format != FORMAT {
            return Err(Error::State(format!("{} uses state format {} but this build reads {FORMAT}", path.display(), state.format)));
        }
        Ok(state)
    }

    /// 原子替换状态文件。
    pub fn save(&self, path: &Path) -> Result<(), Error> {
        let text = migration_state_node(self).to_string();
        let temporary = path.with_extension("json.tmp");
        fs::write(&temporary, text).map_err(|error| Error::State(format!("write {}: {error}", temporary.display())))?;
        // Windows 的 `rename` 不覆盖已存在的目标，所以先删旧文件。中间的窗口期
        // 不影响正确性：丢状态只会让下一次从更早的游标重放，写入本身是 upsert。
        if path.exists() {
            fs::remove_file(path).map_err(|error| Error::State(format!("replace {}: {error}", path.display())))?;
        }
        fs::rename(&temporary, path).map_err(|error| Error::State(format!("replace {}: {error}", path.display())))?;
        Ok(())
    }

    /// 取一张表的断点，缺省时按「尚未开始全量」返回。
    pub fn entry(&self, table: &str) -> Option<&TableState> {
        self.tables.get(table)
    }
}
