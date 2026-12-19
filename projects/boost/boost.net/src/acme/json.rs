//! Minimal JSON helpers for ACME wire documents.
//!
//! Parsing reuses Boost `data-text-json` without its serde feature so the
//! network layer does not pull a serialization framework into its dependency
//! graph. Writing stays deterministic with lexicographically ordered members.

use alloc::{
    format,
    string::{String, ToString},
};
use core::fmt::Write as _;

use data_text_json::JsonValueNode;

use super::error::{AcmeError, AcmeResult};

/// Parse one strict JSON document from a UTF-8 response body.
pub(crate) fn parse(body: &[u8], context: &str) -> AcmeResult<JsonValueNode> {
    let text = core::str::from_utf8(body).map_err(|error| AcmeError::protocol(format!("{context} body is not UTF-8: {error}")))?;
    data_text_json::parse(text).map_err(|error| AcmeError::protocol(format!("{context} body is not JSON: {error}")))
}

/// Encode a string as a JSON string literal with standard escaping.
pub(crate) fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            ch if (ch as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", ch as u32);
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// Encode a boolean as a JSON literal.
pub(crate) fn json_bool(value: bool) -> String {
    if value { "true".to_string() } else { "false".to_string() }
}

/// Encode an object from pre-serialized member values in the given order.
pub(crate) fn json_object(members: &[(&str, String)]) -> String {
    let mut out = String::from("{");
    for (index, (key, value)) in members.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&json_string(key));
        out.push(':');
        out.push_str(value);
    }
    out.push('}');
    out
}

/// Encode an array from pre-serialized item values in the given order.
pub(crate) fn json_array(items: &[String]) -> String {
    let mut out = String::from("[");
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(item);
    }
    out.push(']');
    out
}

/// Collect an array node's elements as a slice.
pub(crate) fn array_items(value: &JsonValueNode) -> Option<&[JsonValueNode]> {
    value.as_array().map(|array| array.elements.as_slice())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_json_strings() {
        assert_eq!(json_string("a\"b\\c\n\u{1}"), "\"a\\\"b\\\\c\\n\\u0001\"");
    }

    #[test]
    fn object_and_array_are_deterministic() {
        let payload = json_object(&[("contact", json_array(&[json_string("mailto:a@b.test")])), ("termsOfServiceAgreed", json_bool(true))]);
        assert_eq!(payload, r#"{"contact":["mailto:a@b.test"],"termsOfServiceAgreed":true}"#);
    }

    #[test]
    fn parses_strict_json_document() {
        let document = parse(br#"{"newNonce":"https://acme.test/nonce","meta":{"externalAccountRequired":true}}"#, "directory").unwrap();
        assert_eq!(document.get("newNonce").and_then(JsonValueNode::as_str), Some("https://acme.test/nonce"));
        assert_eq!(document.get("meta").and_then(|meta| meta.get("externalAccountRequired")).and_then(JsonValueNode::as_bool), Some(true));
        assert!(parse(b"not-json", "directory").is_err());
    }
}
