//! 派生宏合同：覆盖 VMZ 协议实际使用的标注子集。

use data_model::{DataObject, DataValue, FromData, ToData, from_data, to_data};

fn is_zero(value: &u32) -> bool {
    *value == 0
}

#[derive(Debug, Clone, PartialEq, ToData, FromData)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Profile {
    user_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    nick_name: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero")]
    retries: u32,
    #[serde(default = "default_level")]
    level: u8,
    #[serde(rename = "legacy-key")]
    legacy: bool,
    #[serde(skip)]
    ignored: u32,
}

fn default_level() -> u8 {
    7
}

#[test]
fn struct_renames_defaults_and_skips() {
    let profile = Profile {
        user_name: "aster".into(),
        nick_name: None,
        retries: 0,
        level: 7,
        legacy: true,
        ignored: 99,
    };
    let data = to_data(&profile);
    let object = data.as_object().unwrap();
    let keys: Vec<&str> = object.iter().map(|(key, _)| key).collect();
    assert_eq!(keys, ["userName", "level", "legacy-key"]);
    let parsed: Profile = from_data(&data).unwrap();
    assert_eq!(parsed.user_name, "aster");
    assert_eq!(parsed.level, 7);
    assert_eq!(parsed.ignored, 0);

    // 缺省字段使用 default / Option 规则。
    let minimal = parse_json(r#"{"userName":"x","legacy-key":false}"#);
    let parsed: Profile = from_data(&minimal).unwrap();
    assert_eq!(parsed.level, 7);
    assert_eq!(parsed.nick_name, None);
    assert_eq!(parsed.retries, 0);

    // deny_unknown_fields 生效。
    let unknown = parse_json(r#"{"userName":"x","legacy-key":false,"extra":1}"#);
    let error = from_data::<Profile>(&unknown).unwrap_err();
    assert!(error.message().contains("unknown field `extra`"), "{error}");

    // 缺必填字段报错。
    let missing = parse_json(r#"{"userName":"x"}"#);
    let error = from_data::<Profile>(&missing).unwrap_err();
    assert_eq!(error.path(), "$.legacy-key");
}

fn parse_json(text: &str) -> DataValue {
    data_text_json::data::parse_data(text).unwrap()
}

#[derive(Debug, Clone, Copy, PartialEq, ToData, FromData)]
#[serde(rename_all = "kebab-case")]
enum PlanStatus {
    Empty,
    PartiallyReady,
}

#[test]
fn unit_enum_is_string_label() {
    let data = to_data(&PlanStatus::PartiallyReady);
    assert_eq!(data, DataValue::String("partially-ready".into()));
    assert_eq!(from_data::<PlanStatus>(&data).unwrap(), PlanStatus::PartiallyReady);
    let error = from_data::<PlanStatus>(&DataValue::String("other".into())).unwrap_err();
    assert!(error.message().contains("unknown variant `other`"), "{error}");
}

#[derive(Debug, Clone, PartialEq, ToData, FromData)]
#[serde(tag = "kind", rename_all = "kebab-case", rename_all_fields = "camelCase")]
enum Node {
    Text { text_value: String },
    Interp {
        expr: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        binding_id: Option<u32>,
    },
    Pending,
}

#[test]
fn internally_tagged_enum_round_trips() {
    let node = Node::Interp { expr: "count".into(), binding_id: Some(3) };
    let data = to_data(&node);
    let object = data.as_object().unwrap();
    let keys: Vec<&str> = object.iter().map(|(key, _)| key).collect();
    assert_eq!(keys, ["kind", "expr", "bindingId"]);
    assert_eq!(data.get("kind"), Some(&DataValue::String("interp".into())));
    assert_eq!(from_data::<Node>(&data).unwrap(), node);

    let unit = to_data(&Node::Pending);
    assert_eq!(unit.get("kind"), Some(&DataValue::String("pending".into())));
    assert_eq!(from_data::<Node>(&unit).unwrap(), Node::Pending);

    let missing = parse_json(r#"{"expr":"x"}"#);
    let error = from_data::<Node>(&missing).unwrap_err();
    assert!(error.message().contains("missing tag field `kind`"), "{error}");
}

#[derive(Debug, Clone, PartialEq, ToData, FromData)]
#[serde(tag = "kind", content = "value", rename_all = "kebab-case")]
enum Slot {
    Id(u32),
    Name(String),
    Missing,
}

#[test]
fn adjacently_tagged_enum_round_trips() {
    let data = to_data(&Slot::Id(9));
    let keys: Vec<&str> = data.as_object().unwrap().iter().map(|(key, _)| key).collect();
    assert_eq!(keys, ["kind", "value"]);
    assert_eq!(from_data::<Slot>(&data).unwrap(), Slot::Id(9));
    let unit = to_data(&Slot::Missing);
    assert_eq!(unit.as_object().unwrap().len(), 1);
    assert_eq!(from_data::<Slot>(&unit).unwrap(), Slot::Missing);
}

#[derive(Debug, Clone, PartialEq, ToData, FromData)]
#[serde(rename_all = "kebab-case")]
enum External {
    Unit,
    Wrapped(String),
    Pair(u32, u32),
    Fields { inner_name: String },
}

#[test]
fn externally_tagged_enum_round_trips() {
    for value in [
        External::Unit,
        External::Wrapped("hi".into()),
        External::Pair(1, 2),
        External::Fields { inner_name: "n".into() },
    ] {
        let data = to_data(&value);
        assert_eq!(from_data::<External>(&data).unwrap(), value, "{value:?}");
    }
    assert_eq!(to_data(&External::Unit), DataValue::String("unit".into()));
    let wrapped = to_data(&External::Wrapped("hi".into()));
    assert_eq!(wrapped.get("wrapped"), Some(&DataValue::String("hi".into())));
}

#[derive(Debug, Clone, PartialEq, ToData, FromData)]
#[serde(untagged)]
enum Untagged {
    Number(u32),
    Text(String),
}

#[test]
fn untagged_enum_tries_variants_in_order() {
    assert_eq!(from_data::<Untagged>(&DataValue::Integer(4)).unwrap(), Untagged::Number(4));
    assert_eq!(from_data::<Untagged>(&DataValue::String("s".into())).unwrap(), Untagged::Text("s".into()));
    let error = from_data::<Untagged>(&DataValue::Bool(true)).unwrap_err();
    assert!(error.message().contains("did not match any variant"), "{error}");
}

#[derive(Debug, Clone, PartialEq, ToData, FromData)]
struct Wrapper(u64);

#[derive(Debug, Clone, PartialEq, ToData, FromData)]
struct PairStruct(u32, String);

#[derive(Debug, Clone, PartialEq, ToData, FromData)]
struct Empty;

#[test]
fn tuple_unit_and_newtype_structs() {
    assert_eq!(to_data(&Wrapper(u64::MAX)), DataValue::Integer(u64::MAX as i128));
    assert_eq!(from_data::<Wrapper>(&to_data(&Wrapper(5))).unwrap(), Wrapper(5));
    let pair = PairStruct(1, "a".into());
    assert_eq!(from_data::<PairStruct>(&to_data(&pair)).unwrap(), pair);
    assert_eq!(from_data::<Empty>(&DataValue::Null).unwrap(), Empty);
    assert!(from_data::<Empty>(&DataValue::Bool(false)).is_err());
}

#[derive(Debug, Clone, PartialEq, ToData, FromData)]
struct Outer {
    id: u32,
    #[serde(flatten)]
    inner: Inner,
}

#[derive(Debug, Clone, PartialEq, ToData, FromData)]
#[serde(rename_all = "camelCase")]
struct Inner {
    first_name: String,
    age: u8,
}

#[test]
fn flatten_merges_fields_and_reads_remaining_keys() {
    let outer = Outer { id: 1, inner: Inner { first_name: "a".into(), age: 3 } };
    let data = to_data(&outer);
    let keys: Vec<&str> = data.as_object().unwrap().iter().map(|(key, _)| key).collect();
    assert_eq!(keys, ["id", "firstName", "age"]);
    assert_eq!(from_data::<Outer>(&data).unwrap(), outer);
}

mod custom_wire {
    use data_model::{DataError, DataValue};

    pub fn to_data(value: &u16) -> DataValue {
        DataValue::String(format!("{value:04x}"))
    }

    pub fn from_data(value: &DataValue) -> Result<u16, DataError> {
        let text = value
            .as_str()
            .ok_or_else(|| DataError::new("expected hex string"))?;
        u16::from_str_radix(text, 16).map_err(|error| DataError::new(error.to_string()))
    }

    pub fn serialize_hex(value: &u16) -> DataValue {
        to_data(value)
    }

    pub fn deserialize_hex(value: &DataValue) -> Result<u16, DataError> {
        from_data(value)
    }
}

#[derive(Debug, Clone, PartialEq, ToData, FromData)]
struct CustomField {
    #[serde(with = "custom_wire")]
    code: u16,
    #[serde(serialize_with = "custom_wire::serialize_hex", deserialize_with = "custom_wire::deserialize_hex")]
    paired: u16,
}

#[test]
fn with_module_overrides_field_mapping() {
    let value = CustomField { code: 0x00ab, paired: 0x00cd };
    let data = to_data(&value);
    assert_eq!(data.get("code"), Some(&DataValue::String("00ab".into())));
    assert_eq!(data.get("paired"), Some(&DataValue::String("00cd".into())));
    assert_eq!(from_data::<CustomField>(&data).unwrap(), value);
}

#[derive(Debug, Clone, PartialEq, ToData, FromData)]
struct Envelope<T> {
    item: T,
}

#[test]
fn generic_types_add_mapping_bounds() {
    let envelope = Envelope { item: vec![1u32, 2] };
    let data = to_data(&envelope);
    assert_eq!(from_data::<Envelope<Vec<u32>>>(&data).unwrap(), envelope);
}

#[test]
fn custom_object_can_be_encoded_through_json_bridge() {
    let mut object = DataObject::new();
    object.insert("a", DataValue::Integer(1));
    let text = data_text_json::data::to_json_string(&DataValue::Object(object)).unwrap();
    assert_eq!(text, r#"{"a":1}"#);
}
