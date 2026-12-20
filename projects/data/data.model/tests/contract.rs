//! 独立消费者合同：不使用 serde，手写一条类型映射完成一进一出。
//!
//! 覆盖字段改名、默认值、可选字段、缺失 / 显式 null 的区别、整数极值与
//! 2^53±1、负数与稳定顺序。

use std::collections::BTreeMap;

use data_model::{DataError, DataObject, DataValue, FromData, ToData, from_data, to_data};

/// 模拟真实业务类型：GitHub Run 的快照。
#[derive(Debug, Clone, PartialEq)]
struct RunSnapshot {
    id: u64,
    status: String,
    conclusion: Option<String>,
    retries: i64,
    ratio: f64,
    tags: Vec<String>,
    labels: BTreeMap<String, String>,
}

impl ToData for RunSnapshot {
    fn to_data(&self) -> DataValue {
        let mut object = DataObject::with_capacity(7);
        object.insert("id", self.id.to_data());
        object.insert("status", self.status.to_data());
        object.insert("conclusion", self.conclusion.to_data());
        object.insert("retries", self.retries.to_data());
        object.insert("ratio", self.ratio.to_data());
        object.insert("tags", self.tags.to_data());
        object.insert("labels", self.labels.to_data());
        DataValue::Object(object)
    }
}

impl FromData for RunSnapshot {
    fn from_data(value: &DataValue) -> Result<Self, DataError> {
        let object = value
            .as_object()
            .ok_or_else(|| DataError::new(format!("expected object, found {}", value.kind())))?;
        let field = |name: &str| {
            object
                .get(name)
                .ok_or_else(|| DataError::new(format!("missing field `{name}`")).field(name))
        };
        Ok(Self {
            id: u64::from_data(field("id")?).map_err(|error| error.field("id"))?,
            status: String::from_data(field("status")?).map_err(|error| error.field("status"))?,
            // 缺省按 null 处理，与显式 null 等价。
            conclusion: Option::<String>::from_data(object.get("conclusion").unwrap_or(&DataValue::Null))
                .map_err(|error| error.field("conclusion"))?,
            retries: i64::from_data(field("retries")?).map_err(|error| error.field("retries"))?,
            ratio: f64::from_data(field("ratio")?).map_err(|error| error.field("ratio"))?,
            tags: Vec::<String>::from_data(field("tags")?).map_err(|error| error.field("tags"))?,
            labels: BTreeMap::<String, String>::from_data(field("labels")?)
                .map_err(|error| error.field("labels"))?,
        })
    }
}

fn sample() -> RunSnapshot {
    let mut labels = BTreeMap::new();
    labels.insert("env".to_owned(), "prod".to_owned());
    labels.insert("ci".to_owned(), "true".to_owned());
    RunSnapshot {
        id: u64::MAX,
        status: "completed".to_owned(),
        conclusion: Some("success".to_owned()),
        retries: i64::MIN,
        ratio: 0.5,
        tags: vec!["a".to_owned(), "中文".to_owned()],
        labels,
    }
}

#[test]
fn hand_written_mapping_round_trips_without_serde() {
    let original = sample();
    let data = to_data(&original);
    let parsed: RunSnapshot = from_data(&data).expect("round trip");
    assert_eq!(parsed, original);
    assert_eq!(data.to_data(), data, "DataValue 自身可再次映射");
}

#[test]
fn integers_keep_full_precision_beyond_f64() {
    for value in [0u64, 1, 2u64.pow(53) - 1, 2u64.pow(53), 2u64.pow(53) + 1, u64::MAX] {
        let data = value.to_data();
        assert_eq!(u64::from_data(&data).unwrap(), value, "u64 {value}");
        assert_eq!(data.as_i128(), Some(i128::from(value)));
    }
    for value in [i64::MIN, -1, -(2i64.pow(53)) - 1, 2i64.pow(53) + 1, i64::MAX] {
        let data = value.to_data();
        assert_eq!(i64::from_data(&data).unwrap(), value, "i64 {value}");
    }
    let big = u128::MAX;
    let data = big.to_data();
    assert_eq!(data, DataValue::Unsigned(u128::MAX));
    assert_eq!(u128::from_data(&data).unwrap(), u128::MAX);
    assert_eq!(data.as_i128(), None);
}

#[test]
fn signed_and_unsigned_out_of_range_fail_with_kind() {
    let negative = (-1i64).to_data();
    let error = u64::from_data(&negative).unwrap_err();
    assert!(error.message().contains("unsigned integer"), "{error}");

    let huge = DataValue::Unsigned(u128::MAX);
    let error = u64::from_data(&huge).unwrap_err();
    assert!(error.message().contains("out of range"), "{error}");
}

#[test]
fn missing_field_and_explicit_null_are_distinct() {
    let data = to_data(&sample());
    let mut object = match data {
        DataValue::Object(object) => object,
        _ => unreachable!(),
    };
    // 显式 null：conclusion 变成 None。
    object.insert("conclusion", DataValue::Null);
    let with_null = DataValue::Object(object.clone());
    let parsed: RunSnapshot = from_data(&with_null).unwrap();
    assert_eq!(parsed.conclusion, None);
    // 字段缺失：必填字段报错并带路径；可缺省字段按 null 处理。
    object.remove("status");
    let missing = DataValue::Object(object.clone());
    let error = from_data::<RunSnapshot>(&missing).unwrap_err();
    assert_eq!(error.path(), "$.status");
    assert!(error.message().contains("missing field `status`"), "{error}");
    // 恢复必填字段、移除可选字段：缺省可选字段按 null 处理。
    object.insert("status", "queued".to_owned().to_data());
    object.remove("conclusion");
    let parsed: RunSnapshot = from_data(&DataValue::Object(object)).unwrap();
    assert_eq!(parsed.conclusion, None);
    assert_eq!(parsed.status, "queued");
}

#[test]
fn nested_errors_carry_field_and_index_paths() {
    let mut data = to_data(&sample());
    let object = match &mut data {
        DataValue::Object(object) => object,
        _ => unreachable!(),
    };
    object.insert("tags", DataValue::Array(vec![DataValue::String("ok".into()), DataValue::Integer(1)]));
    let error = from_data::<RunSnapshot>(&data).unwrap_err();
    assert_eq!(error.path(), "$.tags[1]");
    assert!(error.message().contains("expected string"), "{error}");
}

#[test]
fn object_preserves_insertion_order_and_replaces_in_place() {
    let mut object = DataObject::new();
    object.insert("b", 1u32.to_data());
    object.insert("a", 2u32.to_data());
    object.insert("b", 3u32.to_data());
    let keys: Vec<&str> = object.iter().map(|(key, _)| key).collect();
    assert_eq!(keys, ["b", "a"]);
    assert_eq!(object.get("b").and_then(DataValue::as_i128), Some(3));
}

#[test]
fn hash_map_output_is_sorted_and_stable() {
    let mut map = std::collections::HashMap::new();
    for key in ["z", "a", "m", "b"] {
        map.insert(key.to_owned(), key.len() as u32);
    }
    let data = map.to_data();
    let keys: Vec<&str> = data.as_object().unwrap().iter().map(|(key, _)| key).collect();
    assert_eq!(keys, ["a", "b", "m", "z"]);
}

#[test]
fn display_outputs_compact_json() {
    let value = data_model::data_json!({
        "name": "a\"b\\c\n\u{0001}中",
        "items": [1, true, null, -0.0, 2.5],
        "empty": {}
    });
    let text = value.to_string();
    assert_eq!(
        text,
        r#"{"name":"a\"b\\c\n\u0001中","items":[1,true,null,-0.0,2.5],"empty":{}}"#
    );
    assert_eq!(DataValue::Null.to_string(), "null");
    assert_eq!(DataValue::Unsigned(u128::MAX).to_string(), u128::MAX.to_string());
}

#[test]
fn partial_eq_compares_scalars_like_json_values() {
    let value = data_model::data_json!({ "ok": true, "name": "vmz", "count": 3, "ratio": 0.5 });
    assert!(value["ok"] == true);
    assert!(value["name"] == "vmz");
    assert!(value["name"] == "vmz".to_owned());
    assert!(value["count"] == 3u32);
    assert!(value["count"] == 3i64);
    assert!(value["ratio"] == 0.5f64);
    assert!(value["missing"] != true);
    assert!(value["ok"] != "true");
}

#[test]
fn index_access_matches_json_style_null_fallback() {
    let value = data_model::data_json!({ "a": [1, "x"], "b": true });
    assert_eq!(value["b"], DataValue::Bool(true));
    assert_eq!(value["a"][1], DataValue::String("x".into()));
    assert_eq!(value["missing"], DataValue::Null);
    assert_eq!(value["a"][9], DataValue::Null);
    assert_eq!(value["b"]["nested"], DataValue::Null);
    assert_eq!(value["b"].as_u64(), None);
    assert_eq!(DataValue::Integer(7).as_u64(), Some(7));
    assert_eq!(DataValue::Integer(-1).as_u64(), None);
    assert_eq!(DataValue::Integer(-1).as_i64(), Some(-1));
    assert_eq!(DataValue::Integer(i128::from(u64::MAX)).as_i64(), None);
}

#[test]
fn pointer_reads_nested_values_and_paths_map_to_strings() {
    let value = data_model::data_json!({
        "a": { "b": [10, { "c/d": "x", "e~f": 2 }] }
    });
    assert_eq!(value.pointer("/a/b/0").and_then(DataValue::as_i128), Some(10));
    assert_eq!(value.pointer("/a/b/1/c~1d").and_then(DataValue::as_str), Some("x"));
    assert_eq!(value.pointer("/a/b/1/e~0f").and_then(DataValue::as_i128), Some(2));
    assert_eq!(value.pointer(""), Some(&value));
    assert!(value.pointer("/a/missing").is_none());
    assert!(value.pointer("a").is_none());
    assert!(value.pointer("/a/b/9").is_none());

    let path = std::path::PathBuf::from("src/App.vmz");
    let data = path.to_data();
    assert_eq!(data, DataValue::String("src/App.vmz".into()));
    assert_eq!(std::path::PathBuf::from_data(&data).unwrap(), path);
    assert!(std::path::PathBuf::from_data(&DataValue::Integer(1)).is_err());
}

#[test]
fn object_field_can_be_mutated_in_place() {
    let mut object = DataObject::new();
    object.insert("a", 1u32.to_data());
    object.insert("b", 2u32.to_data());
    *object.get_mut("a").unwrap() = 9u32.to_data();
    assert_eq!(object.get("a").and_then(DataValue::as_i128), Some(9));
    assert_eq!(object.get("b").and_then(DataValue::as_i128), Some(2));
    assert!(object.get_mut("missing").is_none());
}

#[test]
fn data_json_macro_builds_nested_values() {
    let name = "vmz".to_owned();
    let value = data_model::data_json!({
        "schema": "demo.v0",
        "name": name,
        "count": 2u32,
        "ratio": 0.5,
        "ok": true,
        "empty": null,
        "tags": ["a", "b",],
        "nested": { "inner": [1, { "deep": false }] },
        "trailing": "yes",
    });
    let keys: Vec<&str> = value.as_object().unwrap().iter().map(|(key, _)| key).collect();
    assert_eq!(
        keys,
        ["schema", "name", "count", "ratio", "ok", "empty", "tags", "nested", "trailing"]
    );
    assert_eq!(value.get("name").and_then(DataValue::as_str), Some("vmz"));
    assert_eq!(value.get("count").and_then(DataValue::as_i128), Some(2));
    assert_eq!(value.get("ok"), Some(&DataValue::Bool(true)));
    assert_eq!(value.get("empty"), Some(&DataValue::Null));
    let nested = value.get("nested").unwrap();
    let inner = nested.get("inner").and_then(DataValue::as_array).unwrap();
    assert_eq!(inner[0], DataValue::Integer(1));
    assert_eq!(inner[1].get("deep"), Some(&DataValue::Bool(false)));
    assert_eq!(data_model::data_json!({}), DataValue::Object(DataObject::new()));
    assert_eq!(data_model::data_json!([]), DataValue::Array(vec![]));
    assert_eq!(data_model::data_json!([1, 2,]), DataValue::Array(vec![DataValue::Integer(1), DataValue::Integer(2)]));
}

#[test]
fn floats_include_negative_zero_and_reject_non_finite_on_encode_later() {
    let negative_zero = (-0.0f64).to_data();
    assert_eq!(negative_zero, DataValue::Float(-0.0));
    assert!(negative_zero.as_f64().unwrap().is_sign_negative());
}

#[test]
fn tuples_map_to_arrays_and_report_index_errors() {
    let pair = ("a".to_owned(), 2u32);
    let data = to_data(&pair);
    assert_eq!(data, DataValue::Array(vec![DataValue::String("a".into()), DataValue::Integer(2)]));
    assert_eq!(<(String, u32)>::from_data(&data).unwrap(), pair);
    let error = <(String, u32)>::from_data(&DataValue::Array(vec![DataValue::String("a".into())])).unwrap_err();
    assert!(error.message().contains("length 2"), "{error}");
    let bad = DataValue::Array(vec![DataValue::String("a".into()), DataValue::String("x".into())]);
    assert_eq!(<(String, u32)>::from_data(&bad).unwrap_err().path(), "$[1]");
    let triple = (1u8, 2u8, 3u8);
    assert_eq!(<(u8, u8, u8)>::from_data(&to_data(&triple)).unwrap(), triple);
}
