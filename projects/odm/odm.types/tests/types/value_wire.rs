//! Value wire shapes reject illegal vector and file descriptors and preserve literal precision.

use data_model::{FromData, ToData};
use odm_types::{FileDescriptor, FileManifestRef, Value, VectorValue};

fn valid_digest(seed: u8) -> String {
    let mut text = String::with_capacity(64);
    for i in 0..32 {
        let byte = seed.wrapping_add(i);
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

fn valid_file() -> FileDescriptor {
    FileDescriptor::new(
        valid_digest(0),
        32,
        Some("report.bin".into()),
        Some("application/octet-stream".into()),
        FileManifestRef { hash: valid_digest(1), size: 32 },
    )
    .expect("canonical descriptor")
}

fn parse(source: &str) -> data_model::DataValue {
    data_text_json::data::parse_data(source).expect("valid test JSON")
}

#[test]
fn vector_deserialize_rejects_illegal_shapes() {
    for wire in [
        // zero dimension
        r#"{"dimension":0,"components":[]}"#.to_owned(),
        // dimension / component-count mismatch
        r#"{"dimension":2,"components":[1.0]}"#.to_owned(),
        // non-finite (1e40 overflows f32 into infinity)
        format!(r#"{{"dimension":1,"components":[{}]}}"#, 1e40_f64),
    ] {
        let parsed = VectorValue::from_data(&parse(&wire));
        assert!(parsed.is_err(), "`VectorValue` accepted `{wire}`");
    }
    assert!(VectorValue::new(1, vec![f32::NAN]).is_none());
    assert!(VectorValue::new(1, vec![f32::INFINITY]).is_none());
}

#[test]
fn vector_deserialize_round_trips_valid_values() {
    let vector = VectorValue::new(3, vec![0.5, -0.0, 2.0]).expect("canonical vector");
    let wire = data_text_json::data::to_json_string(&vector.to_data()).expect("serialize");
    let decoded = VectorValue::from_data(&parse(&wire)).expect("deserialize");
    assert_eq!(decoded, vector);
    assert_eq!(decoded.components[1].to_bits(), (-0.0_f32).to_bits());
}

#[test]
fn vector_inside_value_deserialize_is_checked() {
    let illegal = parse(r#"{"Vector": {"dimension": 0, "components": []}}"#);
    assert!(Value::from_data(&illegal).is_err());
    let legal = parse(r#"{"Vector": {"dimension": 1, "components": [1.0]}}"#);
    let decoded = Value::from_data(&legal).expect("deserialize");
    assert!(matches!(decoded, Value::Vector(_)));
}

#[test]
fn file_deserialize_rejects_illegal_shapes() {
    let base = valid_file();
    let name = base.name.clone();
    let media_type = base.media_type.clone();
    let illegal = [
        // uppercase digest
        format!(r#"{{"digest": "{}", "octets": 32, "name": "report.bin", "media_type": "application/octet-stream", "manifest": {{"hash": "{}", "size": 32}}}}"#, valid_digest(0).to_uppercase(), valid_digest(1)),
        // short digest
        format!(r#"{{"digest": "{}", "octets": 32, "name": "report.bin", "media_type": "application/octet-stream", "manifest": {{"hash": "{}", "size": 32}}}}"#, &valid_digest(0)[..63], valid_digest(1)),
        // uppercase manifest hash
        format!(r#"{{"digest": "{}", "octets": 32, "name": "report.bin", "media_type": "application/octet-stream", "manifest": {{"hash": "{}", "size": 32}}}}"#, valid_digest(0), valid_digest(1).to_uppercase()),
        // blank labels
        format!(r#"{{"digest": "{}", "octets": 32, "name": "   ", "media_type": "application/octet-stream", "manifest": {{"hash": "{}", "size": 32}}}}"#, valid_digest(0), valid_digest(1)),
        format!(r#"{{"digest": "{}", "octets": 32, "name": "report.bin", "media_type": "", "manifest": {{"hash": "{}", "size": 32}}}}"#, valid_digest(0), valid_digest(1)),
    ];
    let _ = (name, media_type);
    for wire in illegal {
        let parsed = FileDescriptor::from_data(&parse(&wire));
        assert!(parsed.is_err(), "`FileDescriptor` accepted `{wire}`");
    }
}

#[test]
fn file_deserialize_round_trips_valid_values() {
    let file = valid_file();
    let wire = data_text_json::data::to_json_string(&file.to_data()).expect("serialize");
    let decoded = FileDescriptor::from_data(&parse(&wire)).expect("deserialize");
    assert_eq!(decoded, file);
}

#[test]
fn file_inside_value_deserialize_is_checked() {
    let illegal = parse(&format!(
        r#"{{"File": {{"digest": "{}", "octets": 1, "manifest": {{"hash": "{}", "size": 1}}}}}}"#,
        &valid_digest(0)[..63],
        valid_digest(1)
    ));
    assert!(Value::from_data(&illegal).is_err());
    let legal = data_text_json::data::to_json_string(&Value::File(valid_file()).to_data()).expect("serialize");
    let decoded = Value::from_data(&parse(&legal)).expect("deserialize");
    assert!(matches!(decoded, Value::File(_)));
}

#[test]
fn uint_and_float_pred_literals_keep_full_precision() {
    let (text, kind) = Value::UInt(u64::MAX).as_pred_literal();
    assert_eq!(text, "18446744073709551615");
    assert_eq!(kind, database_query::ir::LiteralKind::UInt);

    for float in [0.1_f64, -0.0, f64::MIN_POSITIVE / 2.0] {
        let (text, kind) = Value::Float(float).as_pred_literal();
        assert_eq!(kind, database_query::ir::LiteralKind::Float);
        let reparsed: f64 = text.parse().expect("canonical float text parses");
        assert_eq!(reparsed.to_bits(), float.to_bits(), "`{text}` must round-trip the exact bit pattern");
    }
}

#[test]
fn float_equality_matches_total_order() {
    assert_eq!(Value::Float(0.5), Value::Float(0.5));
    assert_ne!(Value::Float(0.0), Value::Float(-0.0));
    assert_eq!(Value::UInt(1), Value::UInt(1));
    assert_ne!(Value::UInt(1), Value::Int(1));
}
