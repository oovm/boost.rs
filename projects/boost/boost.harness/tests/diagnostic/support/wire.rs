use boost_harness::diagnostic::wire::{DiagnosticEnvelope, SCHEMA_VERSION};
use data_model::{FromData, ToData};

use super::fixtures::{binary_diagnostic, member_diagnostic, object_diagnostic, sample_set, semantic_diagnostic, text_diagnostic};

#[test]
fn wire_envelope_roundtrip() {
    let envelope = DiagnosticEnvelope::from_set(&sample_set());
    assert_eq!(envelope.schema_version, SCHEMA_VERSION);
    assert_eq!(envelope.diagnostics.len(), 5);

    let json = data_text_json::data::to_json_pretty_string(&envelope.to_data()).unwrap();
    let value = data_text_json::data::parse_data(&json).unwrap();
    let decoded = DiagnosticEnvelope::from_data(&value).unwrap();
    assert_eq!(decoded.diagnostics.len(), 5);
    assert_eq!(decoded.diagnostics[0].code().as_str(), "oak.syntax.unexpected-token");
}

#[test]
fn binary_location_serializes() {
    let diagnostic = binary_diagnostic();
    let json = diagnostic.to_data();
    assert_eq!(json["primary"]["location"]["kind"], "binary");
}

#[test]
#[ignore = "run manually to refresh on-disk JSON fixtures"]
fn write_wire_fixtures() {
    use std::{fs, path::PathBuf};

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    fs::create_dir_all(&root).unwrap();

    let write = |name: &str, value: &data_model::DataValue| {
        let path = root.join(name);
        fs::write(path, data_text_json::data::to_json_pretty_string(value).unwrap() + "\n").unwrap();
    };

    write("text.json", &text_diagnostic().to_data());
    write("binary.json", &binary_diagnostic().to_data());
    write("member.json", &member_diagnostic().to_data());
    write("object.json", &object_diagnostic().to_data());
    write("semantic.json", &semantic_diagnostic().to_data());
    write("envelope.json", &DiagnosticEnvelope::from_set(&sample_set()).to_data());
}
