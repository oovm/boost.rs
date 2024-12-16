//! Locks the public machine code of every `ParseErrorKind` variant.
//!
//! Expected strings are independent literals — the cross-host contract — not
//! values derived from the implementation under test.

use template_input_dejavu::{ParseError, ParseErrorKind};

#[test]
fn each_kind_maps_to_its_public_code() {
    assert_eq!(ParseErrorKind::UnexpectedToken.code(), "dejavu.parse.unexpected-token");
    assert_eq!(ParseErrorKind::TrailingInput.code(), "dejavu.parse.trailing-input");
    assert_eq!(ParseErrorKind::UnclosedExpression.code(), "dejavu.parse.unclosed-expression");
    assert_eq!(ParseErrorKind::UnclosedBlock.code(), "dejavu.parse.unclosed-block");
    assert_eq!(ParseErrorKind::ControlOutsideLoop.code(), "dejavu.parse.control-outside-loop");
}

#[test]
fn parse_error_defaults_to_unexpected_token() {
    let error = ParseError::at("x", "template.dejavu", 0, 1, "boom", "here");
    assert_eq!(error.kind, ParseErrorKind::UnexpectedToken);
    assert_eq!(error.code(), "dejavu.parse.unexpected-token");
}

#[test]
fn with_kind_selects_the_public_code() {
    let error = ParseError::at("x", "template.dejavu", 0, 1, "boom", "here").with_kind(ParseErrorKind::UnclosedBlock);
    assert_eq!(error.kind, ParseErrorKind::UnclosedBlock);
    assert_eq!(error.code(), "dejavu.parse.unclosed-block");
}
