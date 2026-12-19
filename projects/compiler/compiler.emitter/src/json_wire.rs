//! emitter 内部的 JSON 线编码辅助：统一走 `data-text-json` 的 serde-free AST。

use data_text_json::ast::{JsonArray, JsonBoolean, JsonField, JsonNull, JsonNumber, JsonObject, JsonString};
pub(crate) use data_text_json::ast::JsonValueNode;

pub(crate) fn null() -> JsonValueNode {
    JsonValueNode::Null(JsonNull { span: (0..0).into() })
}

pub(crate) fn boolean(value: bool) -> JsonValueNode {
    JsonValueNode::Boolean(JsonBoolean { value, span: (0..0).into() })
}

pub(crate) fn integer(value: i128) -> JsonValueNode {
    JsonValueNode::Number(JsonNumber::from_i128(value))
}

pub(crate) fn string(value: &str) -> JsonValueNode {
    JsonValueNode::String(JsonString { value: value.to_string(), span: (0..0).into() })
}

pub(crate) fn array(items: Vec<JsonValueNode>) -> JsonValueNode {
    JsonValueNode::Array(JsonArray { elements: items, span: (0..0).into() })
}

pub(crate) fn string_array(items: &[String]) -> JsonValueNode {
    array(items.iter().map(|item| string(item)).collect())
}

pub(crate) fn object<K: Into<String>>(fields: Vec<(K, JsonValueNode)>) -> JsonValueNode {
    JsonValueNode::Object(JsonObject {
        fields: fields
            .into_iter()
            .map(|(name, value)| JsonField {
                name: JsonString { value: name.into(), span: (0..0).into() },
                value,
                span: (0..0).into(),
            })
            .collect(),
        span: (0..0).into(),
    })
}

pub(crate) fn encode(value: &JsonValueNode) -> String {
    value.to_string()
}

pub(crate) fn encode_pretty(value: &JsonValueNode) -> String {
    let mut out = String::new();
    write_pretty(value, 0, &mut out);
    out
}

fn write_pretty(value: &JsonValueNode, indent: usize, out: &mut String) {
    match value {
        JsonValueNode::Array(array) if array.elements.is_empty() => out.push_str("[]"),
        JsonValueNode::Array(array) => {
            out.push_str("[\n");
            for (index, item) in array.elements.iter().enumerate() {
                push_indent(out, indent + 2);
                write_pretty(item, indent + 2, out);
                if index + 1 < array.elements.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            push_indent(out, indent);
            out.push(']');
        }
        JsonValueNode::Object(object) if object.fields.is_empty() => out.push_str("{}"),
        JsonValueNode::Object(object) => {
            out.push_str("{\n");
            for (index, field) in object.fields.iter().enumerate() {
                push_indent(out, indent + 2);
                out.push_str(&encode(&string(&field.name.value)));
                out.push_str(": ");
                write_pretty(&field.value, indent + 2, out);
                if index + 1 < object.fields.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            push_indent(out, indent);
            out.push('}');
        }
        other => out.push_str(&encode(other)),
    }
}

fn push_indent(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push(' ');
    }
}

pub(crate) fn parse(text: &str) -> Result<JsonValueNode, String> {
    data_text_json::parse(text)
}

pub(crate) fn parse_bytes(bytes: &[u8]) -> Result<JsonValueNode, String> {
    let text = std::str::from_utf8(bytes).map_err(|error| format!("非 UTF-8 JSON 载荷: {error}"))?;
    parse(text)
}
