use data_text_json::language::{from_str, to_string};

#[derive(Debug, serde::Serialize, serde::Deserialize, PartialEq)]
struct TestStruct {
    name: String,
    age: u32,
    hobbies: Vec<String>,
    address: Address,
}

#[derive(Debug, serde::Serialize, serde::Deserialize, PartialEq)]
struct Address {
    street: String,
    city: String,
    zip: String,
}

#[test]
fn test_serialize_struct() {
    let test_data = TestStruct {
        name: "John Doe".to_string(),
        age: 30,
        hobbies: vec!["reading".to_string(), "hiking".to_string(), "coding".to_string()],
        address: Address { street: "123 Main St".to_string(), city: "New York".to_string(), zip: "10001".to_string() },
    };

    let json = to_string(&test_data).unwrap();
    println!("Serialized JSON:\n{}", json);

    let deserialized: TestStruct = from_str(&json).unwrap();
    assert_eq!(test_data, deserialized);
}

#[test]
fn test_serialize_primitive_types() {
    // Test string
    let s = "hello world";
    let json = to_string(&s).unwrap();
    println!("Serialized string: {}", json);
    let deserialized: String = from_str(&json).unwrap();
    assert_eq!(s, deserialized);

    // Test number
    let n = 42;
    let json = to_string(&n).unwrap();
    println!("Serialized number: {}", json);
    let deserialized: i32 = from_str(&json).unwrap();
    assert_eq!(n, deserialized);

    // Test boolean
    let b = true;
    let json = to_string(&b).unwrap();
    println!("Serialized boolean: {}", json);
    let deserialized: bool = from_str(&json).unwrap();
    assert_eq!(b, deserialized);
}

#[test]
fn test_serialize_collections() {
    // Test vector
    let v = vec![1, 2, 3, 4, 5];
    let json = to_string(&v).unwrap();
    println!("Serialized vector:\n{}", json);
    let deserialized: Vec<i32> = from_str(&json).unwrap();
    assert_eq!(v, deserialized);

    // Test map
    let mut map = std::collections::HashMap::new();
    map.insert("a".to_string(), 1);
    map.insert("b".to_string(), 2);
    map.insert("c".to_string(), 3);
    let json = to_string(&map).unwrap();
    println!("Serialized map:\n{}", json);
    let deserialized: std::collections::HashMap<String, i32> = from_str(&json).unwrap();
    assert_eq!(map, deserialized);
}


#[derive(Debug, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Off,
    #[serde(rename = "16bit", alias = "bit16")]
    Bit16,
}

#[derive(Debug, serde::Serialize, serde::Deserialize, PartialEq)]
struct Feel {
    mode: Mode,
    dither: bool,
    volume: f32,
}

#[test]
fn test_enum_unit_variants_and_aliases() {
    let feel: Feel = from_str(r#"{"mode":"bit16","dither":false,"volume":0.33}"#).unwrap();
    assert_eq!(feel.mode, Mode::Bit16);
    assert!(!feel.dither);
    assert!((feel.volume - 0.33).abs() < 1e-6);
    let rendered = to_string(&feel).unwrap();
    assert!(rendered.contains(r#""volume":0.33"#), "{rendered}");
    let reparsed: Feel = from_str(&rendered).unwrap();
    assert_eq!(reparsed, feel);
}

#[derive(Debug, serde::Serialize, serde::Deserialize, PartialEq)]
enum Message {
    Empty,
    Text(String),
    Pair(i32, i32),
    Point { x: i32, y: i32 },
}

#[test]
fn test_externally_tagged_enum_variants() {
    for value in [
        Message::Empty,
        Message::Text("hi".to_string()),
        Message::Pair(3, 4),
        Message::Point { x: 1, y: 2 },
    ] {
        let rendered = to_string(&value).unwrap();
        assert_eq!(from_str::<Message>(&rendered).unwrap(), value, "{rendered}");
    }
    assert_eq!(from_str::<Message>(r#""Empty""#).unwrap(), Message::Empty);
    assert_eq!(from_str::<Message>(r#"{"Text":"hi"}"#).unwrap(), Message::Text("hi".to_string()));
    assert_eq!(from_str::<Message>(r#"{"Point":{"x":1,"y":2}}"#).unwrap(), Message::Point { x: 1, y: 2 });
}

#[test]
fn test_pretty_serialization_is_indented() {
    let feel = Feel { mode: Mode::Off, dither: true, volume: 0.5 };
    let pretty = data_text_json::to_string_pretty(&feel).unwrap();
    assert!(pretty.lines().count() > 1, "{pretty}");
    assert!(pretty.contains("  \"mode\": \"off\""), "{pretty}");
    assert_eq!(from_str::<Feel>(&pretty).unwrap(), feel);
}


#[derive(Debug, serde::Serialize, serde::Deserialize, PartialEq)]
struct Options {
    map: Option<String>,
    speed: Option<u32>,
}

#[test]
fn test_option_fields_round_trip() {
    let v = Options { map: Some("mp01t4.map".to_string()), speed: None };
    let rendered = to_string(&v).unwrap();
    let reparsed: Options = from_str(&rendered).unwrap();
    assert_eq!(reparsed, v);
    assert_eq!(from_str::<Options>(r#"{"map":null}"#).unwrap(), Options { map: None, speed: None });
}
