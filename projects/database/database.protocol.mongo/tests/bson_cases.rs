//! 移植自 MongoDB 仓 `tests/cases/bson.json` 的字节用例，并补齐全部 BSON 类型。
//!
//! 期望值原样保留：BSON 文档按字节比对，解码结果按扩展 JSON 比对，解码后
//! 再编码必须与输入字节完全一致。断言不放宽。

use data_encoding::representation::Base64;
use database_protocol_mongo::{
    bson::{BsonDocument, BsonValue, double_bits, encode_bson, integral_value, parse_bson, parse_bson_projected, value_to_key},
    decimal128::Decimal128,
    wire::{decode_op_msg_command, decode_op_query_command, encode_op_msg_body},
};
use data_model::{DataObject, DataValue};
use data_text_json::data::parse_data;

/// 夹具内容内联，避免测试依赖运行目录。
const CASES: &str = include_str!("fixtures/bson.json");

/// 夹具里出现过的四种操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    EncodeDocument,
    DecodeDocument,
    EncodeOpMsg,
    DecodeOpMsg,
    DecodeOpQuery,
}

impl Op {
    fn from_name(name: &str) -> Self {
        match name {
            "encodeDocument" => Self::EncodeDocument,
            "decodeDocument" => Self::DecodeDocument,
            "encodeOpMsg" => Self::EncodeOpMsg,
            "decodeOpMsg" => Self::DecodeOpMsg,
            "decodeOpQuery" => Self::DecodeOpQuery,
            other => panic!("unknown fixture op {other}"),
        }
    }
}

/// 逐条跑完夹具里的全部字节用例。
#[test]
fn ports_every_fixture_case() {
    let root: DataValue = parse_data(CASES).expect("fixture is valid json");
    let cases = root["cases"].as_array().expect("fixture has cases");
    assert_eq!(cases.len(), 98, "夹具条数必须与新增的 BSON 类型用例一致");

    for case in cases {
        let id = case["id"].as_str().expect("case id");
        let program = case["program"].as_array().expect("case program");
        assert_eq!(program.len(), 1, "{id}: each case has one step");
        let step = &program[0];
        let op = Op::from_name(step["op"].as_str().expect("step op"));
        let expected = case["checks"][0]["equals"].clone();

        match op {
            Op::EncodeDocument => {
                let document = document_from_json(&step["document"]);
                let bytes = encode_bson(&document);
                assert_eq!(bytes_to_hex(&bytes), expected.as_str().unwrap(), "{id}: encoded bytes");
            }
            Op::EncodeOpMsg => {
                let document = document_from_json(&step["document"]);
                let bytes = encode_op_msg_body(&document);
                assert_eq!(bytes_to_hex(&bytes), expected.as_str().unwrap(), "{id}: encoded body");
            }
            Op::DecodeDocument => {
                let bytes = hex_to_bytes(step["hex"].as_str().expect("hex"));
                let document = parse_bson(&bytes).unwrap_or_else(|error| panic!("{id}: {error:?}"));
                assert_eq!(document_to_json(&document), expected, "{id}: decoded document");
                assert_eq!(encode_bson(&document), bytes, "{id}: re-encoded bytes must match input");
            }
            Op::DecodeOpMsg => {
                let bytes = hex_to_bytes(step["hex"].as_str().expect("hex"));
                let document = decode_op_msg_command(&bytes).unwrap_or_else(|error| panic!("{id}: {error:?}"));
                assert_eq!(document_to_json(&document), expected, "{id}: decoded OP_MSG body");
            }
            Op::DecodeOpQuery => {
                let bytes = hex_to_bytes(step["hex"].as_str().expect("hex"));
                let document = decode_op_query_command(&bytes).unwrap_or_else(|error| panic!("{id}: {error:?}"));
                assert_eq!(document_to_json(&document), expected, "{id}: decoded OP_QUERY body");
            }
        }
    }
}

/// `Undefined` (0x06) 编解码与往返。
#[test]
fn undefined_round_trips() {
    let mut document = BsonDocument::new();
    document.push("a", BsonValue::Undefined);
    let bytes = encode_bson(&document);
    assert_eq!(bytes_to_hex(&bytes), "0800000006610000");

    let parsed = parse_bson(&bytes).expect("undefined decodes");
    assert_eq!(parsed.fields(), &[("a".to_string(), BsonValue::Undefined)]);
    assert_eq!(encode_bson(&parsed), bytes, "undefined round-trips byte for byte");

    assert_ne!(value_to_key(&BsonValue::Undefined), value_to_key(&BsonValue::Null));
}

/// `1`、`1.0` 与 `NumberLong(1)` 落到同一个去重键。
#[test]
fn numbers_share_one_key_space() {
    let integer = value_to_key(&BsonValue::Int32(1));
    assert_eq!(integer, value_to_key(&BsonValue::Int64(1)));
    assert_eq!(integer, value_to_key(&BsonValue::Double(1.0)));

    // 小数 double 与超出 i64 范围的整数各自保留独立键。
    assert_ne!(value_to_key(&BsonValue::Double(1.5)), integer);
    assert_ne!(value_to_key(&BsonValue::Double(1e20)), integer);

    // -0.0 归并到 0.0。
    assert_eq!(value_to_key(&BsonValue::Double(-0.0)), value_to_key(&BsonValue::Double(0.0)));
    assert_eq!(double_bits(-0.0), 0);
    assert_eq!(integral_value(1e20), None);
    assert_eq!(integral_value(f64::NAN), None);
}

/// 负长度与非法长度一律拒绝，不做截断容错。
#[test]
fn rejects_negative_and_invalid_lengths() {
    // 顶层文档长度 -1。
    assert!(parse_bson(&hex_to_bytes("ffffffff00")).is_err());
    // 子文档长度 -4。
    assert!(parse_bson(&hex_to_bytes("0c000000036100ffffffff00")).is_err());
    // 字符串长度 -1。
    assert!(parse_bson(&hex_to_bytes("0c000000026100ffffffff00")).is_err());
    // 二进制长度 -1。
    assert!(parse_bson(&hex_to_bytes("0c000000056100ffffffff00")).is_err());
    // legacy 0x02 的内嵌长度必须与 外层长度 - 4 一致：外层 7，内嵌 2。
    assert!(parse_bson(&hex_to_bytes("14000000056100070000000202000000aabbcc00")).is_err());
    // legacy 0x02 外层长度装不下 4 字节内嵌长度。
    assert!(parse_bson(&hex_to_bytes("100000000561000300000002aabbcc00")).is_err());
    // 二进制声明的载荷长度超过剩余字节。
    assert!(parse_bson(&hex_to_bytes("0f0000000561000300000000010200")).is_err());
}

/// 类型位次与 `mongod 8.0.9` 的 `sort` 顺序一致：`MinKey` 最小、`MaxKey` 最大。
#[test]
fn orders_values_like_mongod() {
    let ordered = [
        BsonValue::MinKey,
        BsonValue::Undefined,
        BsonValue::Null,
        BsonValue::Int32(0),
        BsonValue::String("a".to_string()),
        BsonValue::Document(BsonDocument::new()),
        BsonValue::Array(Vec::new()),
        BsonValue::Binary(database_protocol_mongo::bson::BinaryData::new(0, Vec::new())),
        BsonValue::ObjectId([0; 12]),
        BsonValue::Bool(false),
        BsonValue::DateTime(0),
        BsonValue::Timestamp { t: 0, i: 0 },
        BsonValue::Regex { pattern: String::new(), options: String::new() },
        BsonValue::Code(String::new()),
        BsonValue::CodeWithScope { code: String::new(), scope: BsonDocument::new() },
        BsonValue::MaxKey,
    ];
    for pair in ordered.windows(2) {
        assert_eq!(pair[0].compare(&pair[1]), std::cmp::Ordering::Less, "{:?} must sort before {:?}", pair[0], pair[1]);
    }

    // Date 按毫秒比较，Timestamp 按 (t, i) 比较。
    assert_eq!(BsonValue::DateTime(1).compare(&BsonValue::DateTime(2)), std::cmp::Ordering::Less);
    assert_eq!(BsonValue::Timestamp { t: 1, i: 2 }.compare(&BsonValue::Timestamp { t: 1, i: 5 }), std::cmp::Ordering::Less);
    assert_eq!(BsonValue::Timestamp { t: 2, i: 0 }.compare(&BsonValue::Timestamp { t: 1, i: 5 }), std::cmp::Ordering::Greater);

    // Symbol 与同文本的 String 数值相等，键空间也共用。
    assert_eq!(BsonValue::Symbol("sym".to_string()).compare(&BsonValue::String("sym".to_string())), std::cmp::Ordering::Equal);
    assert_eq!(value_to_key(&BsonValue::Symbol("sym".to_string())), value_to_key(&BsonValue::String("sym".to_string())));
}

/// decimal128 文本与字节双向一致，数值相等归并到同一键。
#[test]
fn decimal128_text_and_keys_round_trip() {
    for text in ["1.5", "-2", "1E+3", "0.001", "1.234567890123456789012345678901234", "0.00", "-0.00", "Infinity", "-Infinity", "NaN"] {
        let decimal = Decimal128::from_str(text).unwrap_or_else(|| panic!("{text} parses"));
        assert_eq!(decimal.as_str(), text, "{text} prints back");
        let reparsed = parse_bson(&{
            let mut document = BsonDocument::new();
            document.push("a", BsonValue::Decimal128(decimal));
            encode_bson(&document)
        })
        .expect("decimal decodes");
        assert_eq!(reparsed.fields()[0].1, BsonValue::Decimal128(decimal), "{text} round-trips through bytes");
    }

    assert_eq!(
        value_to_key(&BsonValue::Decimal128(Decimal128::from_str("1.5").unwrap())),
        value_to_key(&BsonValue::Decimal128(Decimal128::from_str("1.50").unwrap()))
    );
    assert_eq!(value_to_key(&BsonValue::Decimal128(Decimal128::from_str("1.0").unwrap())), value_to_key(&BsonValue::Int32(1)));
    assert_eq!(value_to_key(&BsonValue::Decimal128(Decimal128::from_str("-0.00").unwrap())), value_to_key(&BsonValue::Int32(0)));
}

fn document_from_json(value: &DataValue) -> BsonDocument {
    let map = value.as_object().expect("document must be a json object");
    let mut document = BsonDocument::new();
    for (key, value) in map.iter() {
        document.push(key.to_string(), value_from_json(value));
    }
    document
}

fn value_from_json(value: &DataValue) -> BsonValue {
    match value {
        DataValue::Object(map) => {
            if map.len() == 2 {
                if let (Some(code), Some(scope)) = (map.get("$code"), map.get("$scope")) {
                    return BsonValue::CodeWithScope {
                        code: code.as_str().expect("$code is a string").to_string(),
                        scope: document_from_json(scope),
                    };
                }
            }
            if map.len() == 1 {
                if let Some((tag, payload)) = map.fields().first() {
                    if let Some(parsed) = tagged_value(tag, payload) {
                        return parsed;
                    }
                }
            }
            BsonValue::Document(document_from_json(value))
        }
        DataValue::Array(items) => BsonValue::Array(items.iter().map(value_from_json).collect()),
        DataValue::String(text) => BsonValue::String(text.clone()),
        DataValue::Bool(flag) => BsonValue::Bool(*flag),
        DataValue::Null => BsonValue::Null,
        other => panic!("fixture uses only canonical extended json, got {other}"),
    }
}

fn tagged_value(tag: &str, payload: &DataValue) -> Option<BsonValue> {
    match tag {
        "$numberInt" => Some(BsonValue::Int32(payload.as_str().expect("$numberInt is a string").parse().expect("i32"))),
        "$numberLong" => Some(BsonValue::Int64(payload.as_str().expect("$numberLong is a string").parse().expect("i64"))),
        "$numberDouble" => Some(BsonValue::Double(payload.as_str().expect("$numberDouble is a string").parse().expect("f64"))),
        "$numberDecimal" => {
            Some(BsonValue::Decimal128(Decimal128::from_str(payload.as_str().expect("$numberDecimal is a string")).expect("valid decimal128")))
        }
        "$oid" => {
            let bytes = hex_to_bytes(payload.as_str().expect("$oid is a string"));
            let bytes: [u8; 12] = bytes.try_into().expect("object id is 12 bytes");
            Some(BsonValue::ObjectId(bytes))
        }
        "$binary" => {
            let body = payload.as_object().expect("$binary is an object");
            let bytes = Base64::standard_strict()
                .decode_canonical(body.get("base64").expect("base64").as_str().expect("$binary.base64 is a string"))
                .expect("valid base64");
            let subtype = u8::from_str_radix(body.get("subType").expect("subType").as_str().expect("$binary.subType is a string"), 16)
                .expect("valid subtype");
            Some(BsonValue::Binary(database_protocol_mongo::bson::BinaryData::new(subtype, bytes)))
        }
        "$undefined" => Some(BsonValue::Undefined),
        "$date" => {
            let milliseconds = payload.as_object()?.get("$numberLong")?.as_str()?.parse().expect("$date.$numberLong is an i64");
            Some(BsonValue::DateTime(milliseconds))
        }
        "$timestamp" => {
            let body = payload.as_object().expect("$timestamp is an object");
            Some(BsonValue::Timestamp {
                t: body.get("t").expect("t").as_u64().expect("$timestamp.t") as u32,
                i: body.get("i").expect("i").as_u64().expect("$timestamp.i") as u32,
            })
        }
        "$minKey" => Some(BsonValue::MinKey),
        "$maxKey" => Some(BsonValue::MaxKey),
        "$symbol" => Some(BsonValue::Symbol(payload.as_str().expect("$symbol is a string").to_string())),
        "$regularExpression" => {
            let body = payload.as_object().expect("$regularExpression is an object");
            Some(BsonValue::Regex {
                pattern: body.get("pattern").expect("pattern").as_str().expect("pattern").to_string(),
                options: body.get("options").expect("options").as_str().expect("options").to_string(),
            })
        }
        "$code" => Some(BsonValue::Code(payload.as_str().expect("$code is a string").to_string())),
        "$dbPointer" => {
            let body = payload.as_object().expect("$dbPointer is an object");
            let id = body.get("$id").expect("$id").get("$oid").expect("$oid").as_str().expect("$dbPointer.$id.$oid");
            let bytes = hex_to_bytes(id);
            Some(BsonValue::DbPointer {
                namespace: body.get("$ref").expect("$ref").as_str().expect("$dbPointer.$ref").to_string(),
                id: bytes.try_into().expect("object id is 12 bytes"),
            })
        }
        _ => None,
    }
}

fn document_to_json(document: &BsonDocument) -> DataValue {
    let mut map = DataObject::new();
    for (key, value) in document.fields() {
        map.insert(key.clone(), value_to_json(value));
    }
    DataValue::Object(map)
}

fn value_to_json(value: &BsonValue) -> DataValue {
    match value {
        BsonValue::Document(document) => document_to_json(document),
        BsonValue::Array(items) => DataValue::Array(items.iter().map(value_to_json).collect()),
        BsonValue::String(text) => DataValue::String(text.clone()),
        BsonValue::Int32(number) => tagged_json("$numberInt", number.to_string()),
        BsonValue::Int64(number) => tagged_json("$numberLong", number.to_string()),
        // `{:?}` 输出最短可往返表示，且保留 `0.0` / `-0.0` 的小数形态。
        BsonValue::Double(number) => tagged_json("$numberDouble", format!("{number:?}")),
        BsonValue::Bool(flag) => DataValue::Bool(*flag),
        BsonValue::Null => DataValue::Null,
        BsonValue::Undefined => {
            let mut map = DataObject::new();
            map.insert("$undefined", DataValue::Bool(true));
            DataValue::Object(map)
        }
        BsonValue::ObjectId(bytes) => tagged_json("$oid", bytes_to_hex(bytes)),
        BsonValue::Binary(data) => {
            let mut binary = DataObject::new();
            binary.insert("base64", DataValue::String(Base64::standard_strict().encode_text(&data.bytes)));
            binary.insert("subType", DataValue::String(format!("{:02x}", data.subtype)));
            let mut wrapper = DataObject::new();
            wrapper.insert("$binary", DataValue::Object(binary));
            DataValue::Object(wrapper)
        }
        BsonValue::DateTime(milliseconds) => {
            let mut inner = DataObject::new();
            inner.insert("$numberLong", DataValue::String(milliseconds.to_string()));
            tagged_object("$date", DataValue::Object(inner))
        }
        BsonValue::Timestamp { t, i } => {
            let mut body = DataObject::new();
            body.insert("t", DataValue::from(i64::from(*t)));
            body.insert("i", DataValue::from(i64::from(*i)));
            tagged_object("$timestamp", DataValue::Object(body))
        }
        BsonValue::Decimal128(number) => tagged_json("$numberDecimal", number.as_str()),
        BsonValue::Symbol(text) => tagged_json("$symbol", text.clone()),
        BsonValue::Regex { pattern, options } => {
            let mut body = DataObject::new();
            body.insert("pattern", DataValue::String(pattern.clone()));
            body.insert("options", DataValue::String(options.clone()));
            tagged_object("$regularExpression", DataValue::Object(body))
        }
        BsonValue::Code(code) => tagged_json("$code", code.clone()),
        BsonValue::CodeWithScope { code, scope } => {
            let mut body = DataObject::new();
            body.insert("$code", DataValue::String(code.clone()));
            body.insert("$scope", document_to_json(scope));
            DataValue::Object(body)
        }
        BsonValue::DbPointer { namespace, id } => {
            let mut identifier = DataObject::new();
            identifier.insert("$oid", DataValue::String(bytes_to_hex(id)));
            let mut body = DataObject::new();
            body.insert("$ref", DataValue::String(namespace.clone()));
            body.insert("$id", DataValue::Object(identifier));
            tagged_object("$dbPointer", DataValue::Object(body))
        }
        BsonValue::MinKey => tagged_number("$minKey", 1),
        BsonValue::MaxKey => tagged_number("$maxKey", 1),
    }
}

fn tagged_json(tag: &str, payload: String) -> DataValue {
    tagged_object(tag, DataValue::String(payload))
}

fn tagged_number(tag: &str, payload: i64) -> DataValue {
    tagged_object(tag, DataValue::from(payload))
}

fn tagged_object(tag: &str, payload: DataValue) -> DataValue {
    let mut map = DataObject::new();
    map.insert(tag, payload);
    DataValue::Object(map)
}

fn hex_to_bytes(hex: &str) -> Vec<u8> {
    assert!(hex.len() % 2 == 0, "hex input has an even number of digits");
    (0..hex.len() / 2).map(|index| u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).expect("valid hex")).collect()
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(out, "{byte:02x}").expect("writing to a string cannot fail");
    }
    out
}

/// 投影解码只保留点名的顶层字段，剩余字段按线协议长度跳过。
#[test]
fn projected_parse_keeps_only_named_top_level_fields() {
    let mut nested = BsonDocument::new();
    nested.push("kept".to_string(), BsonValue::Int32(7));
    let mut document = BsonDocument::new();
    document.push("a".to_string(), BsonValue::Document(nested));
    document.push("b".to_string(), BsonValue::String("skipped".to_string()));
    document.push("c".to_string(), BsonValue::Array(vec![BsonValue::Int32(1), BsonValue::Int32(2)]));
    document.push("d".to_string(), BsonValue::Binary(database_protocol_mongo::bson::BinaryData::new(0, vec![1, 2, 3])));
    let bytes = encode_bson(&document);

    let projected = parse_bson_projected(&bytes, &["a".to_string()]).expect("projected parse");
    assert_eq!(projected.fields.len(), 1);
    let BsonValue::Document(nested) = projected.get("a").expect("field a is kept")
    else {
        panic!("a must stay a document");
    };
    assert_eq!(nested.get("kept"), Some(&BsonValue::Int32(7)));

    let nested_path = parse_bson_projected(&bytes, &["a".to_string()]).expect("nested path keeps the subtree");
    assert_eq!(nested_path, projected);

    // 全字段投影与完整解码逐字段一致，跳过的取值不影响结果。
    let all = parse_bson_projected(&bytes, &["a".to_string(), "b".to_string(), "c".to_string(), "d".to_string()]).expect("all fields");
    assert_eq!(all, parse_bson(&bytes).expect("full parse"));
}
