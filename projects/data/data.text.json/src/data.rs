//! 数据表示层桥接：JSON 语法 AST 与格式无关 [`DataValue`] 互转，以及 JSON 文本读写。
//!
//! 语法层 [`JsonValueNode`] 保留源码位置与注释；数据层 [`DataValue`] 只表达值本身。
//! 两者转换规则：
//!
//! - 整数保留精确 `i128`（覆盖 `u64` / `i64` 全域），`-0` 与小数保留为浮点。
//! - 对象按源顺序输出；重复键后者覆盖前者但保留首次出现的位置。
//! - 非有限浮点（`NaN` / `Infinity`）无法编码为 JSON，写出时报错。

use core::range::Range;

use data_model::{DataError, DataObject, DataValue};

use crate::ast::{
    JsonArray, JsonBoolean, JsonField, JsonNull, JsonNumber, JsonObject, JsonString, JsonValueNode,
};
use crate::json5::{self, Json5Error};

fn zero_span() -> Range<usize> {
    (0..0).into()
}

/// 将 JSON 语法节点转为格式无关的数据值。
pub fn to_data(value: &JsonValueNode) -> DataValue {
    match value {
        JsonValueNode::Null(_) => DataValue::Null,
        JsonValueNode::Boolean(boolean) => DataValue::Bool(boolean.value),
        JsonValueNode::Number(number) => match number.integer {
            Some(integer) => DataValue::Integer(integer),
            None => DataValue::Float(number.value),
        },
        JsonValueNode::String(text) => DataValue::String(text.value.clone()),
        JsonValueNode::Array(array) => {
            DataValue::Array(array.elements.iter().map(to_data).collect())
        }
        JsonValueNode::Object(object) => {
            let mut data = DataObject::with_capacity(object.fields.len());
            for field in &object.fields {
                data.insert(field.name.value.clone(), to_data(&field.value));
            }
            DataValue::Object(data)
        }
    }
}

/// 将格式无关的数据值转为 JSON 语法节点。
pub fn from_data(value: &DataValue) -> Result<JsonValueNode, DataError> {
    Ok(match value {
        DataValue::Null => JsonValueNode::Null(JsonNull { span: zero_span() }),
        DataValue::Bool(boolean) => {
            JsonValueNode::Boolean(JsonBoolean { value: *boolean, span: zero_span() })
        }
        DataValue::Integer(integer) => {
            JsonValueNode::Number(JsonNumber::from_i128(*integer))
        }
        DataValue::Unsigned(unsigned) => {
            let integer = i128::try_from(*unsigned).map_err(|_| {
                DataError::new(format!("unsigned integer {unsigned} exceeds JSON i128 range"))
            })?;
            JsonValueNode::Number(JsonNumber::from_i128(integer))
        }
        DataValue::Float(number) => {
            if !number.is_finite() {
                return Err(DataError::new(format!("non-finite float {number} cannot be encoded as JSON")));
            }
            JsonValueNode::Number(JsonNumber::from_f64(*number))
        }
        DataValue::String(text) => {
            JsonValueNode::String(JsonString { value: text.clone(), span: zero_span() })
        }
        DataValue::Array(values) => {
            let mut elements = Vec::with_capacity(values.len());
            for (index, item) in values.iter().enumerate() {
                elements.push(from_data(item).map_err(|error| error.index(index))?);
            }
            JsonValueNode::Array(JsonArray { elements, span: zero_span() })
        }
        DataValue::Object(object) => {
            let mut fields = Vec::with_capacity(object.len());
            for (key, item) in object.iter() {
                let value = from_data(item).map_err(|error| error.field(key))?;
                fields.push(JsonField {
                    name: JsonString { value: key.to_owned(), span: zero_span() },
                    value,
                    span: zero_span(),
                });
            }
            JsonValueNode::Object(JsonObject { fields, span: zero_span() })
        }
    })
}

/// 严格解析 JSON 文本为数据值。
pub fn parse_data(source: &str) -> Result<DataValue, DataError> {
    let node = crate::parse(source).map_err(DataError::new)?;
    Ok(to_data(&node))
}

/// 解析 JSON5 文本（注释、尾逗号、无引号键等）为数据值。
pub fn parse_json5_data(source: &str) -> Result<DataValue, DataError> {
    let node = json5::parse(source).map_err(json5_error_to_data_error)?;
    Ok(to_data(&node))
}

/// 将数据值编码为紧凑、键序稳定的严格 JSON 文本。
pub fn to_json_string(value: &DataValue) -> Result<String, DataError> {
    Ok(from_data(value)?.to_string())
}

/// 将数据值编码为两空格缩进的 JSON5 文本（合法键不加引号）。
pub fn to_json5_string(value: &DataValue) -> Result<String, DataError> {
    Ok(json5::to_string(&from_data(value)?))
}

/// 将数据值编码为两空格缩进的严格 JSON 文本（键带引号，`": "` 分隔，与常见 pretty 布局一致）。
pub fn to_json_pretty_string(value: &DataValue) -> Result<String, DataError> {
    let node = from_data(value)?;
    let mut out = String::new();
    write_pretty(&node, 0, &mut out);
    Ok(out)
}

fn push_indent(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push(' ');
    }
}

fn write_pretty(value: &JsonValueNode, indent: usize, out: &mut String) {
    match value {
        JsonValueNode::Array(array) if array.elements.is_empty() => out.push_str("[]"),
        JsonValueNode::Array(array) => {
            out.push_str("[\n");
            let total = array.elements.len();
            for (index, item) in array.elements.iter().enumerate() {
                push_indent(out, indent + 2);
                write_pretty(item, indent + 2, out);
                if index + 1 < total {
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
            let total = object.fields.len();
            for (index, field) in object.fields.iter().enumerate() {
                push_indent(out, indent + 2);
                out.push_str(&crate::ast::quote_json_string(&field.name.value));
                out.push_str(": ");
                write_pretty(&field.value, indent + 2, out);
                if index + 1 < total {
                    out.push(',');
                }
                out.push('\n');
            }
            push_indent(out, indent);
            out.push('}');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

fn json5_error_to_data_error(error: Json5Error) -> DataError {
    DataError::new(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_writes_back_with_stable_bytes() {
        let source = r#"{"b":1,"a":[true,null,"x\n中"],"big":18446744073709551615,"neg":-9223372036854775808}"#;
        let data = parse_data(source).unwrap();
        assert_eq!(data.get("big").and_then(DataValue::as_i128), Some(18446744073709551615));
        assert_eq!(data.get("neg").and_then(DataValue::as_i128), Some(i64::MIN as i128));
        let written = to_json_string(&data).unwrap();
        assert_eq!(written, source);
        assert_eq!(parse_data(&written).unwrap(), data);
    }

    #[test]
    fn preserves_two_pow_53_neighbours_and_negative_zero() {
        let data = parse_data("[9007199254740991,9007199254740992,9007199254740993,-0,-0.0,1.5]").unwrap();
        let values = data.as_array().unwrap();
        assert_eq!(values[0], DataValue::Integer(9007199254740991));
        assert_eq!(values[2], DataValue::Integer(9007199254740993));
        // 浮点文本保留小数点，`-0.0` 写为 `-0.0`，再次解析写回字节稳定。
        let written = to_json_string(&data).unwrap();
        assert_eq!(written, "[9007199254740991,9007199254740992,9007199254740993,-0.0,-0.0,1.5]");
        assert_eq!(to_json_string(&parse_data(&written).unwrap()).unwrap(), written);
        let negative_zero = values[3].as_f64().unwrap();
        assert!(negative_zero == 0.0 && negative_zero.is_sign_negative());
    }

    #[test]
    fn duplicate_keys_keep_first_position_and_last_value() {
        let data = parse_data(r#"{"a":1,"b":2,"a":3}"#).unwrap();
        let keys: Vec<&str> = data.as_object().unwrap().iter().map(|(key, _)| key).collect();
        assert_eq!(keys, ["a", "b"]);
        assert_eq!(data.get("a").and_then(DataValue::as_i128), Some(3));
    }

    #[test]
    fn json5_comments_and_trailing_commas_bridge_to_data() {
        let data = parse_json5_data("{ // note\n name: 'vmz', list: [1, 2,], }").unwrap();
        assert_eq!(data.get("name").and_then(DataValue::as_str), Some("vmz"));
        assert_eq!(data.get("list").and_then(DataValue::as_array).map(<[DataValue]>::len), Some(2));
    }

    #[test]
    fn rejects_non_finite_and_oversized_unsigned_on_encode() {
        let nan = DataValue::Float(f64::NAN);
        assert!(to_json_string(&nan).unwrap_err().message().contains("non-finite"));
        let huge = DataValue::Unsigned(u128::MAX);
        assert!(to_json_string(&huge).unwrap_err().message().contains("exceeds JSON i128 range"));
    }

    #[test]
    fn nested_encode_error_carries_path() {
        let mut object = DataObject::new();
        object.insert("items", DataValue::Array(vec![DataValue::Float(f64::INFINITY)]));
        let error = to_json_string(&DataValue::Object(object)).unwrap_err();
        assert_eq!(error.path(), "$.items[0]");
    }

    #[test]
    fn invalid_json_reports_error_instead_of_panicking() {
        assert!(parse_data("{not json").is_err());
        assert!(parse_json5_data("{not json").is_err());
    }

    #[test]
    fn display_and_encoder_agree_byte_for_byte() {
        let data = parse_data(r#"{"a":[1,true,null,"x\"y\n\u0001中"],"f":1.5,"n":-0,"e":{}}"#).unwrap();
        assert_eq!(data.to_string(), to_json_string(&data).unwrap());
    }

    #[test]
    fn pretty_json_matches_two_space_layout() {
        let data = parse_data(r#"{"a":1,"b":[true,{"c":null}],"d":{},"e":[]}"#).unwrap();
        let pretty = to_json_pretty_string(&data).unwrap();
        let expected = "{\n  \"a\": 1,\n  \"b\": [\n    true,\n    {\n      \"c\": null\n    }\n  ],\n  \"d\": {},\n  \"e\": []\n}";
        assert_eq!(pretty, expected);
        assert_eq!(parse_data(&pretty).unwrap(), data);
    }
}
