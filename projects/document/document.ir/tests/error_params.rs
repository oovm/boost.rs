//! Frozen error-parameter contract tests.
//!
//! Each stable code owns one payload shape. These tests hold that shape still:
//! typed construction fills it, serialisation uses the frozen keys, strict
//! parsing refuses unstructured or over-filled payloads, and a code without the
//! data its shape needs refuses to ship a half-formed object.

use document_ir::error::{
    codes,
    params::{ErrorParams, ObjectKind, ParamError},
};

const CODES: [&str; 11] = [
    codes::ARGUMENT_INVALID,
    codes::BUDGET_EXCEEDED,
    codes::DOCUMENT_NOT_FOUND,
    codes::REVISION_CONFLICT,
    codes::OBJECT_NOT_FOUND,
    codes::OBJECT_UNSUPPORTED,
    codes::FORMAT_INVALID,
    codes::FORMAT_UNSUPPORTED,
    codes::IO_READ,
    codes::IO_WRITE,
    codes::IO_EXISTS,
];

/// One fully-populated payload per frozen code.
fn sample_params() -> Vec<ErrorParams> {
    vec![
        ErrorParams::ArgumentInvalid { reason: "`steps` must be a positive integer".to_owned() },
        ErrorParams::BudgetExceeded,
        ErrorParams::DocumentNotFound { handle: Some(7) },
        ErrorParams::RevisionConflict { actual: 7, expected: Some(6) },
        ErrorParams::NotFound { kind: ObjectKind::Block, id: "42".to_owned() },
        ErrorParams::Unsupported { operation: "edit operation".to_owned(), name: "graph.reparent".to_owned() },
        ErrorParams::FormatInvalid { format: "docx".to_owned(), reason: "the document part is not valid XML".to_owned() },
        ErrorParams::FormatUnsupported { format: "odt".to_owned() },
        ErrorParams::IoRead { path: "report.docx".to_owned(), kind: "NotFound".to_owned() },
        ErrorParams::IoWrite { path: "report.docx".to_owned() },
        ErrorParams::IoExists { path: "report.docx".to_owned() },
    ]
}

#[test]
fn every_frozen_code_fills_its_shape_and_round_trips() {
    let mut seen = Vec::new();
    for params in sample_params() {
        let code = params.code();
        let json = params.to_json();
        assert!(json.is_object(), "{code} carries an object payload");
        let parsed = ErrorParams::parse(code, &json).expect("the serialised payload parses back");
        assert_eq!(parsed, params, "serialising and parsing {code} is lossless");
        seen.push(code);
    }
    seen.sort_unstable();
    seen.dedup();
    let mut expected = CODES.to_vec();
    expected.sort_unstable();
    assert_eq!(seen, expected, "every frozen code is covered");
}

#[test]
fn typed_construction_uses_the_frozen_keys() {
    let json = ErrorParams::ArgumentInvalid { reason: "`steps` is too deep".to_owned() }.to_json();
    assert_eq!(json, data_model::data_json!({ "reason": "`steps` is too deep" }));

    let json = ErrorParams::BudgetExceeded.to_json();
    assert_eq!(json, data_model::data_json!({}));

    let json = ErrorParams::DocumentNotFound { handle: Some(7) }.to_json();
    assert_eq!(json, data_model::data_json!({ "handle": 7 }));

    let json = ErrorParams::RevisionConflict { actual: 7, expected: Some(6) }.to_json();
    assert_eq!(json, data_model::data_json!({ "actual": 7, "expected": 6 }));

    let json = ErrorParams::RevisionConflict { actual: 7, expected: None }.to_json();
    assert_eq!(json, data_model::data_json!({ "actual": 7 }), "an undeclared expected revision stays absent");

    let json = ErrorParams::NotFound { kind: ObjectKind::Block, id: "42".to_owned() }.to_json();
    assert_eq!(json, data_model::data_json!({ "kind": "block", "id": "42" }));

    let json = ErrorParams::Unsupported { operation: "merge mode".to_owned(), name: "append".to_owned() }.to_json();
    assert_eq!(json, data_model::data_json!({ "operation": "merge mode", "name": "append" }));

    let json = ErrorParams::FormatInvalid { format: "docx".to_owned(), reason: "bad part".to_owned() }.to_json();
    assert_eq!(json, data_model::data_json!({ "format": "docx", "reason": "bad part" }));

    let json = ErrorParams::IoRead { path: "report.docx".to_owned(), kind: "PermissionDenied".to_owned() }.to_json();
    assert_eq!(json, data_model::data_json!({ "path": "report.docx", "kind": "PermissionDenied" }));
}

#[test]
fn a_document_without_a_handle_stays_valid() {
    let json = ErrorParams::DocumentNotFound { handle: None }.to_json();
    assert_eq!(json, data_model::data_json!({}), "a session with no open document names no handle");
    assert_eq!(
        ErrorParams::parse(codes::DOCUMENT_NOT_FOUND, &json),
        Ok(ErrorParams::DocumentNotFound { handle: None })
    );
}

#[test]
fn strict_parsing_rejects_unstructured_payloads() {
    for payload in [data_model::data_json!(null), data_model::data_json!("the document is gone"), data_model::data_json!([1, 2])] {
        assert_eq!(
            ErrorParams::parse(codes::BUDGET_EXCEEDED, &payload),
            Err(ParamError::NotAnObject),
            "a payload must be an object, not prose or a bare value"
        );
    }

    assert_eq!(
        ErrorParams::parse(codes::DOCUMENT_NOT_FOUND, &data_model::data_json!({ "handle": "7" })),
        Err(ParamError::WrongType("handle")),
        "a handle must be a number"
    );
    assert_eq!(
        ErrorParams::parse(codes::OBJECT_NOT_FOUND, &data_model::data_json!({ "kind": "block" })),
        Err(ParamError::Missing("id")),
        "a location without its identity is refused"
    );
    assert_eq!(
        ErrorParams::parse(codes::OBJECT_NOT_FOUND, &data_model::data_json!({ "kind": "block", "id": "42", "reason": "x" })),
        Err(ParamError::UnknownKey("reason".to_owned())),
        "keys outside the frozen shape are refused"
    );
    assert_eq!(
        ErrorParams::parse(codes::OBJECT_NOT_FOUND, &data_model::data_json!({ "kind": "widget", "id": "42" })),
        Err(ParamError::UnknownKind("widget".to_owned())),
        "an object kind outside the frozen set is refused"
    );
    assert_eq!(
        ErrorParams::parse(codes::REVISION_CONFLICT, &data_model::data_json!({ "actual": "7" })),
        Err(ParamError::Missing("actual")),
        "a revision must be a number"
    );
    assert_eq!(
        ErrorParams::parse(codes::BUDGET_EXCEEDED, &data_model::data_json!({ "reason": "gone" })),
        Err(ParamError::UnknownKey("reason".to_owned())),
        "a parameterless code accepts no parameters"
    );
    assert_eq!(
        ErrorParams::parse("document/unknown", &data_model::data_json!({})),
        Err(ParamError::UnknownCode("document/unknown".to_owned())),
        "an unknown code has no frozen shape"
    );
    assert_eq!(
        ErrorParams::parse(codes::FORMAT_UNSUPPORTED, &data_model::data_json!({ "format": 3 })),
        Err(ParamError::Missing("format")),
        "a format must be a string"
    );
    assert_eq!(
        ErrorParams::parse(codes::IO_READ, &data_model::data_json!({ "path": "report.docx" })),
        Err(ParamError::Missing("kind")),
        "an OS error kind is part of the frozen payload"
    );
}

#[test]
fn the_code_and_shape_ignore_the_display_text() {
    let first = ErrorParams::ArgumentInvalid { reason: "cannot undo 3 step(s)".to_owned() };
    let second = ErrorParams::ArgumentInvalid { reason: "three undo steps are unavailable".to_owned() };

    assert_eq!(first.code(), second.code(), "rewording never moves the code");
    let keys = |value: &data_model::DataValue| {
        value.as_object().expect("object").iter().map(|(key, _)| key.to_owned()).collect::<Vec<_>>()
    };
    assert_eq!(keys(&first.to_json()), keys(&second.to_json()), "rewording never moves the payload keys");
    assert_eq!(keys(&first.to_json()), vec!["reason".to_owned()], "the rejection reason is the only parameter");
}
