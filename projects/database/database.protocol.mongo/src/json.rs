//! Extended JSON 桥，供非 Rust 宿主调用命令原语。
//!
//! BSON 压平成普通 JSON 会丢精度，因此值一律使用 MongoDB Extended JSON 形态：
//! `{"$oid": ...}`、`{"$numberInt": ...}`、`{"$numberLong": ...}`、
//! `{"$numberDouble": ...}`、`{"$binary": {...}}`、
//! `{"$date": {"$numberLong": ...}}`、`{"$timestamp": {...}}`、
//! `{"$minKey": 1}`、`{"$maxKey": 1}`、`{"$numberDecimal": ...}`、
//! `{"$regularExpression": {...}}`、`{"$code": ...}` 以及旧式的
//! `{"$undefined": true}`。
//!
//! 输出始终是规范形态。输入此外还接受宽松写法
//! `{"$date": "<ISO-8601>"}` 与 `{"$date": <毫秒数>}`。

use crate::{
    bson::{BinaryData, BsonDocument, BsonValue},
    decimal128::Decimal128,
};
use data_model::{DataObject, DataValue};

/// 把一个 BSON 值转换成 Extended JSON 形态。
pub fn to_json(value: &BsonValue) -> DataValue {
    match value {
        BsonValue::Document(document) => DataValue::Object(to_json_document(document)),
        BsonValue::Array(items) => DataValue::Array(items.iter().map(to_json).collect()),
        BsonValue::String(text) => DataValue::String(text.clone()),
        BsonValue::Int32(number) => tagged("$numberInt", number.to_string()),
        BsonValue::Int64(number) => tagged("$numberLong", number.to_string()),
        BsonValue::Double(number) => tagged("$numberDouble", double_text(*number)),
        BsonValue::Decimal128(number) => tagged("$numberDecimal", number.as_str()),
        BsonValue::Bool(flag) => DataValue::Bool(*flag),
        BsonValue::Null => DataValue::Null,
        BsonValue::Undefined => {
            let mut wrapper = DataObject::new();
            wrapper.insert("$undefined".to_string(), DataValue::Bool(true));
            DataValue::Object(wrapper)
        }
        BsonValue::ObjectId(bytes) => tagged("$oid", hex_encode(bytes)),
        BsonValue::Binary(binary) => {
            let mut payload = DataObject::new();
            payload.insert("base64".to_string(), DataValue::String(base64_encode(&binary.bytes)));
            payload.insert("subType".to_string(), DataValue::String(format!("{:02x}", binary.subtype)));
            let mut wrapper = DataObject::new();
            wrapper.insert("$binary".to_string(), DataValue::Object(payload));
            DataValue::Object(wrapper)
        }
        BsonValue::DateTime(milliseconds) => {
            let mut payload = DataObject::new();
            payload.insert("$numberLong".to_string(), DataValue::String(milliseconds.to_string()));
            tagged_object("$date", DataValue::Object(payload))
        }
        BsonValue::Timestamp { t, i } => {
            let mut payload = DataObject::new();
            payload.insert("t".to_string(), DataValue::from(i64::from(*t)));
            payload.insert("i".to_string(), DataValue::from(i64::from(*i)));
            tagged_object("$timestamp", DataValue::Object(payload))
        }
        BsonValue::MinKey => tagged_number("$minKey", 1),
        BsonValue::MaxKey => tagged_number("$maxKey", 1),
        BsonValue::Symbol(text) => tagged("$symbol", text.clone()),
        BsonValue::Regex { pattern, options } => {
            let mut payload = DataObject::new();
            payload.insert("pattern".to_string(), DataValue::String(pattern.clone()));
            payload.insert("options".to_string(), DataValue::String(options.clone()));
            tagged_object("$regularExpression", DataValue::Object(payload))
        }
        BsonValue::Code(code) => tagged("$code", code.clone()),
        BsonValue::CodeWithScope { code, scope } => {
            let mut wrapper = DataObject::new();
            wrapper.insert("$code".to_string(), DataValue::String(code.clone()));
            wrapper.insert("$scope".to_string(), DataValue::Object(to_json_document(scope)));
            DataValue::Object(wrapper)
        }
        BsonValue::DbPointer { namespace, id } => {
            let mut identifier = DataObject::new();
            identifier.insert("$oid".to_string(), DataValue::String(hex_encode(id)));
            let mut payload = DataObject::new();
            payload.insert("$ref".to_string(), DataValue::String(namespace.clone()));
            payload.insert("$id".to_string(), DataValue::Object(identifier));
            tagged_object("$dbPointer", DataValue::Object(payload))
        }
    }
}

/// 把一个 BSON 文档转换成 Extended JSON 对象。
pub fn to_json_document(document: &BsonDocument) -> DataObject {
    let mut object = DataObject::new();
    for (key, value) in &document.fields {
        object.insert(key.clone(), to_json(value));
    }
    object
}

/// 把 Extended JSON 值解析回 BSON。
pub fn from_json(value: &DataValue) -> Result<BsonValue, String> {
    match value {
        DataValue::Null => Ok(BsonValue::Null),
        DataValue::Bool(flag) => Ok(BsonValue::Bool(*flag)),
        DataValue::String(text) => Ok(BsonValue::String(text.clone())),
        DataValue::Array(items) => Ok(BsonValue::Array(items.iter().map(from_json).collect::<Result<Vec<_>, _>>()?)),
        DataValue::Integer(number) => {
            if let Ok(integer) = i64::try_from(*number) {
                if i32::try_from(integer).is_ok() { Ok(BsonValue::Int32(integer as i32)) } else { Ok(BsonValue::Int64(integer)) }
            }
            else {
                Ok(BsonValue::Double(*number as f64))
            }
        }
        DataValue::Unsigned(number) => {
            if let Ok(integer) = i64::try_from(*number) {
                if i32::try_from(integer).is_ok() { Ok(BsonValue::Int32(integer as i32)) } else { Ok(BsonValue::Int64(integer)) }
            }
            else {
                Ok(BsonValue::Double(*number as f64))
            }
        }
        DataValue::Float(number) => Ok(BsonValue::Double(*number)),
        DataValue::Object(object) => {
            // `CodeWithScope` 是唯一不采用单键包装的 Extended JSON 形态：
            // 它把 `$code` 与 `$scope` 并列携带。
            if object.contains_key("$scope") {
                let code = object.get("$code").and_then(DataValue::as_str).ok_or_else(|| "`$code` is required next to `$scope`".to_string())?;
                let scope = object.get("$scope").and_then(DataValue::as_object).ok_or_else(|| "`$scope` must be an object".to_string())?;
                return Ok(BsonValue::CodeWithScope { code: code.to_string(), scope: from_json_document(scope)? });
            }
            if object.len() == 1
                && let Some((tag, payload)) = object.iter().next()
                && let Some(parsed) = parse_tagged(tag, payload)?
            {
                return Ok(parsed);
            }
            let mut document = BsonDocument::new();
            for (key, item) in object.iter() {
                document.push(key.to_string(), from_json(item)?);
            }
            Ok(BsonValue::Document(document))
        }
    }
}

/// 把 Extended JSON 对象解析成 BSON 文档。
pub fn from_json_document(object: &DataObject) -> Result<BsonDocument, String> {
    let mut document = BsonDocument::new();
    for (key, value) in object.iter() {
        document.push(key.to_string(), from_json(value)?);
    }
    Ok(document)
}

/// 把 Extended JSON 文本解析成 BSON 命令文档。
pub fn document_from_json(text: &str) -> Result<BsonDocument, String> {
    let value = data_text_json::data::parse_data(text).map_err(|error| format!("invalid JSON: {error}"))?;
    match from_json(&value)? {
        BsonValue::Document(document) => Ok(document),
        _ => Err("a JSON object is required".to_string()),
    }
}

/// 把 BSON 文档序列化成 Extended JSON 文本。
///
/// 直接按 BSON 结构写文本：一次遍历、一份输出缓冲，不再先建一棵
/// `serde_json::Value` 再序列化。输出与
/// `DataValue::Object(to_json_document(document)).to_string()` 逐字节一致。
pub fn document_to_json(document: &BsonDocument) -> String {
    let mut text = String::new();
    write_document(&mut text, document);
    text
}

/// 把 BSON 值序列化成 Extended JSON 文本。
pub fn value_to_json_text(value: &BsonValue) -> String {
    let mut text = String::new();
    write_json_value(&mut text, value);
    text
}

fn write_document(text: &mut String, document: &BsonDocument) {
    text.push('{');
    for (position, (key, value)) in document.fields.iter().enumerate() {
        if position > 0 {
            text.push(',');
        }
        write_json_string(text, key);
        text.push(':');
        write_json_value(text, value);
    }
    text.push('}');
}

/// 单键包装的 Extended JSON 形态：`{"<tag>":"<payload>"}`。
fn write_tagged_string(text: &mut String, tag: &str, payload: &str) {
    text.push('{');
    write_json_string(text, tag);
    text.push(':');
    write_json_string(text, payload);
    text.push('}');
}

fn write_json_value(text: &mut String, value: &BsonValue) {
    match value {
        BsonValue::Document(document) => write_document(text, document),
        BsonValue::Array(items) => {
            text.push('[');
            for (position, item) in items.iter().enumerate() {
                if position > 0 {
                    text.push(',');
                }
                write_json_value(text, item);
            }
            text.push(']');
        }
        BsonValue::String(content) => write_json_string(text, content),
        BsonValue::Int32(number) => write_tagged_string(text, "$numberInt", &number.to_string()),
        BsonValue::Int64(number) => write_tagged_string(text, "$numberLong", &number.to_string()),
        BsonValue::Double(number) => write_tagged_string(text, "$numberDouble", &double_text(*number)),
        BsonValue::Decimal128(number) => write_tagged_string(text, "$numberDecimal", &number.as_str()),
        BsonValue::Bool(flag) => text.push_str(if *flag { "true" } else { "false" }),
        BsonValue::Null => text.push_str("null"),
        BsonValue::Undefined => text.push_str(r#"{"$undefined":true}"#),
        BsonValue::ObjectId(bytes) => {
            text.push_str(r#"{"$oid":""#);
            write_hex(text, bytes);
            text.push_str(r#""}"#);
        }
        BsonValue::Binary(binary) => {
            text.push_str(r#"{"$binary":{"base64":""#);
            write_base64(text, &binary.bytes);
            text.push_str(r#"","subType":""#);
            write_hex(text, &[binary.subtype]);
            text.push_str(r#""}}"#);
        }
        BsonValue::DateTime(milliseconds) => {
            text.push_str(r#"{"$date":{"$numberLong":""#);
            text.push_str(&milliseconds.to_string());
            text.push_str(r#""}}"#);
        }
        BsonValue::Timestamp { t, i } => {
            text.push_str(r#"{"$timestamp":{"t":"#);
            text.push_str(&t.to_string());
            text.push_str(r#","i":"#);
            text.push_str(&i.to_string());
            text.push_str("}}");
        }
        BsonValue::MinKey => text.push_str(r#"{"$minKey":1}"#),
        BsonValue::MaxKey => text.push_str(r#"{"$maxKey":1}"#),
        BsonValue::Symbol(content) => write_tagged_string(text, "$symbol", content),
        BsonValue::Regex { pattern, options } => {
            text.push_str(r#"{"$regularExpression":{"pattern":"#);
            write_json_string(text, pattern);
            text.push_str(r#","options":"#);
            write_json_string(text, options);
            text.push_str("}}");
        }
        BsonValue::Code(code) => write_tagged_string(text, "$code", code),
        BsonValue::CodeWithScope { code, scope } => {
            text.push('{');
            write_json_string(text, "$code");
            text.push(':');
            write_json_string(text, code);
            text.push(',');
            write_json_string(text, "$scope");
            text.push(':');
            write_document(text, scope);
            text.push('}');
        }
        BsonValue::DbPointer { namespace, id } => {
            text.push_str(r#"{"$dbPointer":{"$ref":"#);
            write_json_string(text, namespace);
            text.push_str(r#","$id":{"$oid":""#);
            write_hex(text, id);
            text.push_str(r#""}}}"#);
        }
    }
}

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

fn write_hex(text: &mut String, bytes: &[u8]) {
    for byte in bytes {
        text.push(HEX_DIGITS[(byte >> 4) as usize] as char);
        text.push(HEX_DIGITS[(byte & 0x0f) as usize] as char);
    }
}

fn write_base64(text: &mut String, bytes: &[u8]) {
    for chunk in bytes.chunks(3) {
        let triple = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let value = (u32::from(triple[0]) << 16) | (u32::from(triple[1]) << 8) | u32::from(triple[2]);
        for position in 0..4 {
            if position <= chunk.len() {
                text.push(BASE64_ALPHABET[((value >> (18 - 6 * position)) & 0x3f) as usize] as char);
            }
            else {
                text.push('=');
            }
        }
    }
}

/// JSON 字符串字面量，转义规则与 `serde_json` 相同：只转义引号、反斜杠与
/// 控制字符，非 ASCII 原样写 UTF-8。
fn write_json_string(text: &mut String, value: &str) {
    text.push('"');
    let mut start = 0_usize;
    for (index, byte) in value.bytes().enumerate() {
        match byte {
            b'"' | b'\\' | 0x00..=0x1f => {}
            _ => continue,
        }
        text.push_str(&value[start..index]);
        match byte {
            b'"' => text.push_str("\\\""),
            b'\\' => text.push_str("\\\\"),
            0x08 => text.push_str("\\b"),
            0x0c => text.push_str("\\f"),
            b'\n' => text.push_str("\\n"),
            b'\r' => text.push_str("\\r"),
            b'\t' => text.push_str("\\t"),
            control => {
                text.push_str("\\u00");
                text.push(HEX_DIGITS[(control >> 4) as usize] as char);
                text.push(HEX_DIGITS[(control & 0x0f) as usize] as char);
            }
        }
        start = index + 1;
    }
    text.push_str(&value[start..]);
    text.push('"');
}

fn tagged(tag: &str, payload: String) -> DataValue {
    let mut object = DataObject::new();
    object.insert(tag.to_string(), DataValue::String(payload));
    DataValue::Object(object)
}

fn tagged_object(tag: &str, payload: DataValue) -> DataValue {
    let mut object = DataObject::new();
    object.insert(tag.to_string(), payload);
    DataValue::Object(object)
}

fn tagged_number(tag: &str, payload: i64) -> DataValue {
    let mut object = DataObject::new();
    object.insert(tag.to_string(), DataValue::from(payload));
    DataValue::Object(object)
}

/// Extended JSON 会把非有限浮点数写成文本，而不是 Rust 的 `inf` / `NaN` 调试形态。
fn double_text(number: f64) -> String {
    if number.is_nan() {
        "NaN".to_string()
    }
    else if number.is_infinite() {
        if number.is_sign_positive() { "Infinity".to_string() } else { "-Infinity".to_string() }
    }
    else {
        format!("{number:?}")
    }
}

fn parse_tagged(tag: &str, payload: &DataValue) -> Result<Option<BsonValue>, String> {
    match tag {
        "$oid" => {
            let text = payload.as_str().ok_or_else(|| "`$oid` must be a string".to_string())?;
            let bytes = hex_decode(text)?;
            let identifier: [u8; 12] = bytes.try_into().map_err(|_| "`$oid` must hold 12 bytes".to_string())?;
            Ok(Some(BsonValue::ObjectId(identifier)))
        }
        "$numberInt" => {
            let text = payload.as_str().ok_or_else(|| "`$numberInt` must be a string".to_string())?;
            let number: i32 = text.parse().map_err(|_| format!("invalid `$numberInt` value `{text}`"))?;
            Ok(Some(BsonValue::Int32(number)))
        }
        "$numberLong" => {
            let text = payload.as_str().ok_or_else(|| "`$numberLong` must be a string".to_string())?;
            let number: i64 = text.parse().map_err(|_| format!("invalid `$numberLong` value `{text}`"))?;
            Ok(Some(BsonValue::Int64(number)))
        }
        "$numberDouble" => {
            let text = payload.as_str().ok_or_else(|| "`$numberDouble` must be a string".to_string())?;
            let number: f64 = text.parse().map_err(|_| format!("invalid `$numberDouble` value `{text}`"))?;
            Ok(Some(BsonValue::Double(number)))
        }
        "$undefined" => {
            if payload.as_bool() != Some(true) {
                return Err("`$undefined` must be true".to_string());
            }
            Ok(Some(BsonValue::Undefined))
        }
        "$binary" => {
            let object = payload.as_object().ok_or_else(|| "`$binary` must be an object".to_string())?;
            let encoded = object.get("base64").and_then(DataValue::as_str).ok_or_else(|| "`$binary.base64` is required".to_string())?;
            let subtype = object.get("subType").and_then(DataValue::as_str).ok_or_else(|| "`$binary.subType` is required".to_string())?;
            let subtype = u8::from_str_radix(subtype, 16).map_err(|_| format!("invalid `$binary.subType` value `{subtype}`"))?;
            Ok(Some(BsonValue::Binary(BinaryData::new(subtype, base64_decode(encoded)?))))
        }
        "$date" => {
            // 规范形态是 `{"$numberLong": "<ms>"}`。宽松形态接受 ISO-8601 字符串
            // 或裸毫秒数。
            let milliseconds = match payload {
                DataValue::String(text) => parse_iso8601_millis(text)?,
                DataValue::Integer(number) => i64::try_from(*number).map_err(|_| "`$date` must hold whole milliseconds".to_string())?,
                DataValue::Unsigned(number) => i64::try_from(*number).map_err(|_| "`$date` must hold whole milliseconds".to_string())?,
                DataValue::Object(object) => {
                    let text = object
                        .get("$numberLong")
                        .and_then(DataValue::as_str)
                        .ok_or_else(|| "`$date` object must hold `$numberLong`".to_string())?;
                    text.parse().map_err(|_| format!("invalid `$date` value `{text}`"))?
                }
                _ => return Err("`$date` must be an ISO-8601 string, a number or `$numberLong`".to_string()),
            };
            Ok(Some(BsonValue::DateTime(milliseconds)))
        }
        "$timestamp" => {
            let object = payload.as_object().ok_or_else(|| "`$timestamp` must be an object".to_string())?;
            let t = timestamp_part(object.get("t"), "t")?;
            let i = timestamp_part(object.get("i"), "i")?;
            Ok(Some(BsonValue::Timestamp { t, i }))
        }
        "$minKey" => {
            if payload.as_i64() != Some(1) {
                return Err("`$minKey` must be 1".to_string());
            }
            Ok(Some(BsonValue::MinKey))
        }
        "$maxKey" => {
            if payload.as_i64() != Some(1) {
                return Err("`$maxKey` must be 1".to_string());
            }
            Ok(Some(BsonValue::MaxKey))
        }
        "$numberDecimal" => {
            let text = payload.as_str().ok_or_else(|| "`$numberDecimal` must be a string".to_string())?;
            let number = Decimal128::from_str(text).ok_or_else(|| format!("invalid `$numberDecimal` value `{text}`"))?;
            Ok(Some(BsonValue::Decimal128(number)))
        }
        "$symbol" => {
            let text = payload.as_str().ok_or_else(|| "`$symbol` must be a string".to_string())?;
            Ok(Some(BsonValue::Symbol(text.to_string())))
        }
        "$regularExpression" => {
            let object = payload.as_object().ok_or_else(|| "`$regularExpression` must be an object".to_string())?;
            let pattern =
                object.get("pattern").and_then(DataValue::as_str).ok_or_else(|| "`$regularExpression.pattern` is required".to_string())?;
            let options =
                object.get("options").and_then(DataValue::as_str).ok_or_else(|| "`$regularExpression.options` is required".to_string())?;
            Ok(Some(BsonValue::Regex { pattern: pattern.to_string(), options: options.to_string() }))
        }
        "$code" => {
            let text = payload.as_str().ok_or_else(|| "`$code` must be a string".to_string())?;
            Ok(Some(BsonValue::Code(text.to_string())))
        }
        "$dbPointer" => {
            let object = payload.as_object().ok_or_else(|| "`$dbPointer` must be an object".to_string())?;
            let namespace = object.get("$ref").and_then(DataValue::as_str).ok_or_else(|| "`$dbPointer.$ref` is required".to_string())?;
            let identifier = object
                .get("$id")
                .and_then(DataValue::as_object)
                .and_then(|identifier| identifier.get("$oid"))
                .and_then(DataValue::as_str)
                .ok_or_else(|| "`$dbPointer.$id` must hold `$oid`".to_string())?;
            let bytes = hex_decode(identifier)?;
            let id: [u8; 12] = bytes.try_into().map_err(|_| "`$dbPointer.$id` must hold 12 bytes".to_string())?;
            Ok(Some(BsonValue::DbPointer { namespace: namespace.to_string(), id }))
        }
        _ => Ok(None),
    }
}

fn timestamp_part(value: Option<&DataValue>, name: &str) -> Result<u32, String> {
    let number = value.and_then(DataValue::as_u64).ok_or_else(|| format!("`$timestamp.{name}` must be a uint32"))?;
    u32::try_from(number).map_err(|_| format!("`$timestamp.{name}` must be a uint32"))
}

/// 把宽松写法的 `$date` ISO-8601 文本解析成纪元毫秒。
///
/// 接受形态：`YYYY-MM-DDTHH:MM:SS[.fff][Z|±HH:MM]`。缺省时区按 UTC 读取；
/// `mongod` 始终写 `Z` 或显式时区偏移。
fn parse_iso8601_millis(text: &str) -> Result<i64, String> {
    let bad = || format!("invalid ISO-8601 date `{text}`");
    let mut rest = text;
    let year: i64 = take_digits(&mut rest, 4, &bad)?.parse().map_err(|_| bad())?;
    expect(&mut rest, '-', &bad)?;
    let month: u32 = take_digits(&mut rest, 2, &bad)?.parse().map_err(|_| bad())?;
    expect(&mut rest, '-', &bad)?;
    let day: u32 = take_digits(&mut rest, 2, &bad)?.parse().map_err(|_| bad())?;
    expect(&mut rest, 'T', &bad)?;
    let hour: i64 = take_digits(&mut rest, 2, &bad)?.parse().map_err(|_| bad())?;
    expect(&mut rest, ':', &bad)?;
    let minute: i64 = take_digits(&mut rest, 2, &bad)?.parse().map_err(|_| bad())?;
    expect(&mut rest, ':', &bad)?;
    let second: i64 = take_digits(&mut rest, 2, &bad)?.parse().map_err(|_| bad())?;

    let mut milliseconds = 0_i64;
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return Err(bad());
        }
        let padded = format!("{:0<3}", &fraction[..digits]);
        milliseconds = padded[..3].parse().map_err(|_| bad())?;
        rest = &fraction[digits..];
    }

    let offset_minutes = if let Some(tail) = rest.strip_prefix('Z').or_else(|| rest.strip_prefix('z')) {
        rest = tail;
        0
    }
    else if rest.is_empty() {
        0
    }
    else {
        let sign = match rest.as_bytes()[0] {
            b'+' => 1,
            b'-' => -1,
            _ => return Err(bad()),
        };
        rest = &rest[1..];
        let hours: i64 = take_digits(&mut rest, 2, &bad)?.parse().map_err(|_| bad())?;
        rest = rest.strip_prefix(':').unwrap_or(rest);
        let minutes: i64 = take_digits(&mut rest, 2, &bad)?.parse().map_err(|_| bad())?;
        sign * (hours * 60 + minutes)
    };
    if !rest.is_empty() {
        return Err(bad());
    }
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return Err(bad());
    }

    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second - offset_minutes * 60;
    Ok(seconds * 1_000 + milliseconds)
}

fn take_digits<'a>(rest: &mut &'a str, count: usize, bad: &dyn Fn() -> String) -> Result<&'a str, String> {
    if rest.len() < count {
        return Err(bad());
    }
    let (head, tail) = rest.split_at(count);
    if !head.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(bad());
    }
    *rest = tail;
    Ok(head)
}

fn expect(rest: &mut &str, character: char, bad: &dyn Fn() -> String) -> Result<(), String> {
    match rest.strip_prefix(character) {
        Some(tail) => {
            *rest = tail;
            Ok(())
        }
        None => Err(bad()),
    }
}

/// 前推格里高利历相对 1970-01-01 的天数（Howard Hinnant 的 `days_from_civil`，
/// 在对外暴露的整个 i64 范围内都是精确的）。
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = if month > 2 { month - 3 } else { month + 9 } as i64;
    let day_of_year = (153 * month_prime + 2) / 5 + day as i64 - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn hex_decode(text: &str) -> Result<Vec<u8>, String> {
    if !text.len().is_multiple_of(2) {
        return Err("hex string must have an even length".to_string());
    }
    let mut bytes = Vec::with_capacity(text.len() / 2);
    let characters: Vec<char> = text.chars().collect();
    for pair in characters.chunks(2) {
        let byte = u8::from_str_radix(&format!("{}{}", pair[0], pair[1]), 16).map_err(|_| "hex string is not valid".to_string())?;
        bytes.push(byte);
    }
    Ok(bytes)
}

const BASE64_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// 标准 base64 编码；`$binary` 的 `base64` 字段与登记键共用同一实现。
pub fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let triple = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let value = (u32::from(triple[0]) << 16) | (u32::from(triple[1]) << 8) | u32::from(triple[2]);
        for position in 0..4 {
            if position <= chunk.len() {
                out.push(BASE64_ALPHABET[((value >> (18 - 6 * position)) & 0x3f) as usize] as char);
            }
            else {
                out.push('=');
            }
        }
    }
    out
}

fn base64_decode(text: &str) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for character in text.chars() {
        if character == '=' {
            break;
        }
        let index =
            BASE64_ALPHABET.iter().position(|candidate| *candidate as char == character).ok_or_else(|| "invalid base64".to_string())? as u32;
        buffer = (buffer << 6) | index;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    Ok(bytes)
}
