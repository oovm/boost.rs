//! 数据表示层桥接：TOML 语法 AST 与格式无关 [`DataValue`] 互转，以及 TOML 文本读写。
//!
//! 语法层 [`TomlRoot`] 保留源码位置与格式细节；数据层 [`DataValue`] 只表达值本身。
//! 转换规则：
//!
//! - 整数保留精确 `i128`，浮点保留 `f64`（`nan` / `inf` 文本按 TOML 规则输出）。
//! - 日期时间没有独立数据变体，保留为字符串。
//! - 对象按源顺序输出；表与表数组按 TOML 文档结构写出。
//! - `null` 在 TOML 中没有对应值，写出时报错。

use data_model::{DataObject, DataValue};
use data_text_core::TextError;

use crate::ast::{
    TomlArrayOfTables, TomlItem, TomlKey, TomlKeySegment, TomlRoot, TomlTable, TomlValueNode,
};

/// 将 TOML 语法根节点转为格式无关的数据值。
pub fn to_data(root: &TomlRoot) -> DataValue {
    let mut document = DataValue::Object(DataObject::new());
    let mut current: Vec<PathSeg> = Vec::new();

    for item in &root.items {
        match item {
            TomlItem::KeyValue(kv) => {
                let segments = key_segments(&kv.key);
                let node = value_node_to_data(&kv.value);
                insert_key_value(&mut document, &current, segments, node);
            }
            TomlItem::Table(table) => {
                let path = table_path(table);
                ensure_object(&mut document, &path);
                for kv in &table.items {
                    let segments = key_segments(&kv.key);
                    let node = value_node_to_data(&kv.value);
                    insert_key_value(&mut document, &path, segments, node);
                }
                current = path;
            }
            TomlItem::ArrayOfTables(aot) => {
                let segments = aot_segments(aot);
                let index = push_table_into_array(&mut document, &segments);
                let mut path: Vec<PathSeg> = segments.into_iter().map(PathSeg::Key).collect();
                path.push(PathSeg::Index(index));
                for kv in &aot.items {
                    let segments = key_segments(&kv.key);
                    let node = value_node_to_data(&kv.value);
                    insert_key_value(&mut document, &path, segments, node);
                }
                current = path;
            }
        }
    }

    document
}

/// 严格解析 TOML 文本为数据值。
///
/// 顶层不是 TOML 文档（例如标量、数组或内联表）时，按单个值解析。
pub fn parse_data(source: &str) -> Result<DataValue, TextError> {
    let parsed = crate::parse(source);
    let value = match parsed {
        Ok(root) => to_data(&root),
        Err(error) => {
            if source.trim().is_empty() {
                return Ok(DataValue::Object(DataObject::new()));
            }
            return parse_wrapped_value(source).map_err(|_| error);
        }
    };

    if value.as_object().map_or(true, DataObject::is_empty) && !source.trim().is_empty() {
        return parse_wrapped_value(source);
    }
    Ok(value)
}

fn parse_wrapped_value(source: &str) -> Result<DataValue, TextError> {
    let wrapped = format!("__value__ = {source}");
    let root = crate::parse(&wrapped)?;
    let value = to_data(&root);
    Ok(value.get("__value__").cloned().unwrap_or(DataValue::Null))
}

/// 将数据值编码为 TOML 文档文本。
///
/// 顶层对象写成 `key = value` 行与 `[table]` / `[[array.of.tables]]` 段；
/// 其它顶层值写成单个 TOML 值。
pub fn to_toml_string(value: &DataValue) -> Result<String, TextError> {
    let mut output = String::new();
    match value {
        DataValue::Object(object) => write_table(&mut output, object, &mut Vec::new())?,
        other => {
            output.push_str(&format_value(other)?);
            output.push('\n');
        }
    }
    Ok(output)
}

/// A segment of a path into the document value tree.
#[derive(Clone)]
enum PathSeg {
    Key(String),
    Index(usize),
}

fn key_segments(key: &TomlKey) -> Vec<String> {
    key.segments
        .iter()
        .map(|segment| match segment {
            TomlKeySegment::Bare(bare) => bare.name.clone(),
            TomlKeySegment::Quoted(quoted) => quoted.value.clone(),
        })
        .collect()
}

fn table_path(table: &TomlTable) -> Vec<PathSeg> {
    key_segments(&table.header.key).into_iter().map(PathSeg::Key).collect()
}

fn aot_segments(aot: &TomlArrayOfTables) -> Vec<String> {
    key_segments(&aot.header.key)
}

fn empty_object() -> DataValue {
    DataValue::Object(DataObject::new())
}

/// Walks `path`, creating tables as needed and descending into the last element of arrays of tables.
///
/// A `Key` followed by an `Index` resolves to the array itself, so the index can pick one
/// element; otherwise an existing array of tables is traversed through its last element.
fn ensure_object<'a>(mut node: &'a mut DataValue, path: &[PathSeg]) -> &'a mut DataValue {
    for (position, segment) in path.iter().enumerate() {
        let next_is_index = matches!(path.get(position + 1), Some(PathSeg::Index(_)));
        node = match segment {
            PathSeg::Key(key) => {
                if !matches!(node, DataValue::Object(_)) {
                    *node = empty_object();
                }
                let table = match node {
                    DataValue::Object(table) => table,
                    _ => unreachable!("node was just normalized to a table"),
                };
                if !table.contains_key(key) {
                    table.insert(key.clone(), empty_object());
                }
                let entry = table.get_mut(key).expect("entry exists");
                if next_is_index {
                    entry
                }
                else if matches!(entry, DataValue::Array(_)) {
                    if let DataValue::Array(items) = entry {
                        if items.is_empty() {
                            items.push(empty_object());
                        }
                        items.last_mut().expect("array is non-empty")
                    }
                    else {
                        unreachable!("entry was just checked to be an array")
                    }
                }
                else {
                    entry
                }
            }
            PathSeg::Index(index) => {
                if !matches!(node, DataValue::Array(_)) {
                    *node = DataValue::Array(Vec::new());
                }
                let items = match node {
                    DataValue::Array(items) => items,
                    _ => unreachable!("node was just normalized to an array"),
                };
                while items.len() <= *index {
                    items.push(empty_object());
                }
                &mut items[*index]
            }
        };
    }
    node
}

/// Appends a new table to the array of tables at `path`, returning its index.
fn push_table_into_array(base: &mut DataValue, path: &[String]) -> usize {
    let (last, parents) = path.split_last().expect("array of tables path must not be empty");
    let parent_path: Vec<PathSeg> = parents.iter().cloned().map(PathSeg::Key).collect();
    let parent = ensure_object(base, &parent_path);
    let table = match parent {
        DataValue::Object(table) => table,
        _ => unreachable!("ensure_object always returns a table"),
    };

    if !matches!(table.get(last), Some(DataValue::Array(_))) {
        table.insert(last.clone(), DataValue::Array(Vec::new()));
    }
    let entry = table.get_mut(last).expect("entry was just inserted");
    let items = match entry {
        DataValue::Array(items) => items,
        _ => unreachable!("entry was just normalized to an array"),
    };
    items.push(empty_object());
    items.len() - 1
}

/// Inserts `value` under `key_segments`, relative to `current`.
fn insert_key_value(base: &mut DataValue, current: &[PathSeg], key_segments: Vec<String>, value: DataValue) {
    let mut path = current.to_vec();
    let (last, parents) = key_segments.split_last().expect("key must not be empty");
    path.extend(parents.iter().cloned().map(PathSeg::Key));
    let parent = ensure_object(base, &path);
    if let DataValue::Object(table) = parent {
        table.insert(last.clone(), value);
    }
}

/// 将语法值节点转换为数据值。
fn value_node_to_data(value: &TomlValueNode) -> DataValue {
    match value {
        TomlValueNode::String(s) => DataValue::String(s.value.clone()),
        TomlValueNode::Integer(i) => DataValue::Integer(i128::from(i.value)),
        TomlValueNode::Float(f) => DataValue::Float(f.value),
        TomlValueNode::Boolean(b) => DataValue::Bool(b.value),
        TomlValueNode::DateTime(dt) => DataValue::String(dt.value.clone()),
        TomlValueNode::Array(a) => {
            DataValue::Array(a.items.iter().map(value_node_to_data).collect())
        }
        TomlValueNode::InlineTable(t) => {
            let mut table = empty_object();
            for kv in &t.items {
                let segments = key_segments(&kv.key);
                let node = value_node_to_data(&kv.value);
                insert_key_value(&mut table, &[], segments, node);
            }
            table
        }
    }
}

fn write_table(output: &mut String, table: &DataObject, path: &mut Vec<String>) -> Result<(), TextError> {
    let mut keys: Vec<&str> = table.iter().map(|(key, _)| key).collect();
    keys.sort_unstable();

    for key in &keys {
        let value = table.get(key).expect("key comes from the table");
        if value.is_object() || is_array_of_tables(value) {
            continue;
        }
        output.push_str(&format!("{} = {}\n", format_key(key), format_value(value)?));
    }

    for key in &keys {
        let value = table.get(key).expect("key comes from the table");
        if let DataValue::Object(child) = value {
            if !output.is_empty() && !output.ends_with("\n\n") {
                output.push('\n');
            }
            path.push((*key).to_owned());
            output.push_str(&format!("[{}]\n", format_path(path)));
            write_table(output, child, path)?;
            path.pop();
        }
    }

    for key in &keys {
        let value = table.get(key).expect("key comes from the table");
        if !is_array_of_tables(value) {
            continue;
        }
        let DataValue::Array(items) = value else { continue };
        path.push((*key).to_owned());
        for item in items {
            let DataValue::Object(child) = item else { continue };
            output.push('\n');
            output.push_str(&format!("[[{}]]\n", format_path(path)));
            write_table(output, child, path)?;
        }
        path.pop();
    }
    Ok(())
}

fn is_array_of_tables(value: &DataValue) -> bool {
    matches!(value, DataValue::Array(items) if !items.is_empty() && items.iter().all(DataValue::is_object))
}

fn format_path(path: &[String]) -> String {
    path.iter().map(|segment| format_key(segment)).collect::<Vec<_>>().join(".")
}

fn format_key(key: &str) -> String {
    if !key.is_empty() && key.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-') {
        key.to_string()
    }
    else {
        format!("\"{}\"", escape_string(key))
    }
}

fn format_value(value: &DataValue) -> Result<String, TextError> {
    Ok(match value {
        DataValue::Null => return Err(TextError::custom_error("TOML does not support null values")),
        DataValue::Bool(value) => value.to_string(),
        DataValue::Integer(value) => {
            let integer = i64::try_from(*value)
                .map_err(|_| TextError::custom_error(format!("integer {value} exceeds TOML i64 range")))?;
            integer.to_string()
        }
        DataValue::Unsigned(value) => {
            let integer = i64::try_from(*value)
                .map_err(|_| TextError::custom_error(format!("integer {value} exceeds TOML i64 range")))?;
            integer.to_string()
        }
        DataValue::Float(value) => format_float(*value),
        DataValue::String(text) => format!("\"{}\"", escape_string(text)),
        DataValue::Array(items) => {
            let items = items.iter().map(format_value).collect::<Result<Vec<_>, _>>()?;
            format!("[{}]", items.join(", "))
        }
        DataValue::Object(object) => {
            let mut keys: Vec<&str> = object.iter().map(|(key, _)| key).collect();
            keys.sort_unstable();
            let items = keys
                .iter()
                .map(|key| Ok(format!("{} = {}", format_key(key), format_value(object.get(key).expect("key exists"))?)))
                .collect::<Result<Vec<_>, TextError>>()?;
            format!("{{{}}}", items.join(", "))
        }
    })
}

fn format_float(value: f64) -> String {
    if value.is_nan() {
        "nan".to_string()
    }
    else if value.is_infinite() {
        if value.is_sign_negative() { "-inf".to_string() } else { "inf".to_string() }
    }
    else if value.fract() == 0.0 {
        format!("{value:.1}")
    }
    else {
        value.to_string()
    }
}

fn escape_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ch if ch.is_control() => out.push_str(&format!("\\u{:04X}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out
}
