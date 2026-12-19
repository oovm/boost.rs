//! 保序 JSON 值。
//!
//! `exports`/`imports` 的条件对象必须按 package.json 中的**书写顺序**逐键匹配
//! （Node 语义：条件顺序是作者责任）。这里保留 Boost `data.text.json` AST 的
//! 字段顺序，收集为 `Vec<(String, Json)>`，object 键严格按文档出现顺序入列。

use std::fmt::Write as _;

use data_text_json::JsonValueNode;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Json {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Json>),
    /// 键按文档书写顺序排列。
    Object(Vec<(String, Json)>),
}

impl Json {
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        let node = data_text_json::parse(text)?;
        Ok(Self::from_node(&node))
    }

    fn from_node(node: &JsonValueNode) -> Self {
        match node {
            JsonValueNode::Null(_) => Self::Null,
            JsonValueNode::Boolean(value) => Self::Bool(value.value),
            JsonValueNode::Number(value) => Self::Number(value.value),
            JsonValueNode::String(value) => Self::String(value.value.clone()),
            JsonValueNode::Array(array) => Self::Array(array.elements.iter().map(Self::from_node).collect()),
            JsonValueNode::Object(object) => {
                Self::Object(object.fields.iter().map(|field| (field.name.value.clone(), Self::from_node(&field.value))).collect())
            }
        }
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(text) => Some(text),
            _ => None,
        }
    }

    pub(crate) fn as_object(&self) -> Option<&[(String, Json)]> {
        match self {
            Self::Object(entries) => Some(entries),
            _ => None,
        }
    }

    pub(crate) fn get(&self, key: &str) -> Option<&Json> {
        self.as_object()?.iter().find(|(name, _)| name == key).map(|(_, value)| value)
    }

    /// 紧凑 JSON 文本（无多余空白）。
    pub(crate) fn to_compact_string(&self) -> String {
        let mut out = String::new();
        self.write_compact(&mut out);
        out
    }

    /// 两空格缩进 JSON 文本（与 `serde_json::to_string_pretty` 同形）。
    pub(crate) fn to_pretty_string(&self) -> String {
        let mut out = String::new();
        self.write_pretty(&mut out, 0);
        out
    }

    fn write_compact(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(true) => out.push_str("true"),
            Self::Bool(false) => out.push_str("false"),
            Self::Number(number) => write_number(*number, out),
            Self::String(text) => out.push_str(&escape_string(text)),
            Self::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    item.write_compact(out);
                }
                out.push(']');
            }
            Self::Object(entries) => {
                out.push('{');
                for (index, (key, value)) in entries.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    out.push_str(&escape_string(key));
                    out.push(':');
                    value.write_compact(out);
                }
                out.push('}');
            }
        }
    }

    fn write_pretty(&self, out: &mut String, indent: usize) {
        match self {
            Self::Null | Self::Bool(_) | Self::Number(_) | Self::String(_) => self.write_compact(out),
            Self::Array(items) => {
                if items.is_empty() {
                    out.push_str("[]");
                    return;
                }
                out.push_str("[\n");
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push_str(",\n");
                    }
                    push_indent(out, indent + 2);
                    item.write_pretty(out, indent + 2);
                }
                out.push('\n');
                push_indent(out, indent);
                out.push(']');
            }
            Self::Object(entries) => {
                if entries.is_empty() {
                    out.push_str("{}");
                    return;
                }
                out.push_str("{\n");
                for (index, (key, value)) in entries.iter().enumerate() {
                    if index > 0 {
                        out.push_str(",\n");
                    }
                    push_indent(out, indent + 2);
                    out.push_str(&escape_string(key));
                    out.push_str(": ");
                    value.write_pretty(out, indent + 2);
                }
                out.push('\n');
                push_indent(out, indent);
                out.push('}');
            }
        }
    }
}

fn push_indent(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push(' ');
    }
}

fn write_number(number: f64, out: &mut String) {
    if number.is_finite() && number.fract() == 0.0 && number.abs() < 9e15 {
        let _ = write!(out, "{}", number as i64);
    }
    else {
        let _ = write!(out, "{number}");
    }
}

/// JSON 字符串字面量（含引号与转义）。
pub(crate) fn escape_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            ch if (ch as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", ch as u32);
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}
