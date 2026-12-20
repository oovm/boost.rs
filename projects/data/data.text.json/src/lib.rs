#![doc = include_str!("readme.md")]
#![feature(new_range_api)]
#![feature(portable_simd)]
#![warn(missing_docs)]

/// AST module.
pub mod ast;
/// Builder module.
pub mod builder;
/// 数据表示层桥接：AST 与 `DataValue` 互转及 JSON 文本读写。
pub mod data;
/// JSON5 parser and printer over the JSON data model.
pub mod json5;

// pub mod formatter;

/// Type definitions module.
/// Language configuration module.
pub mod language;
/// Lexer module.
pub mod lexer;

/// Parser module.
pub mod parser;

pub use crate::{
    ast::{JsonRoot, JsonValueNode},
    builder::JsonBuilder,
    language::JsonLanguage,
    lexer::JsonLexer,
    parser::JsonParser,
};

#[cfg(feature = "serde")]
pub use crate::language::to_string;

#[cfg(feature = "serde")]
pub use crate::language::from_str;

/// Parses a JSON string into a `JsonValueNode` AST.
pub fn parse(json: &str) -> Result<crate::ast::JsonValueNode, String> {
    use data_text_core::{Builder, parser::session::ParseSession, source::SourceText};
    let language = JsonLanguage::default();
    let builder = JsonBuilder::new(&language);
    let source = SourceText::new(json.to_string());
    let mut cache = ParseSession::default();
    let result = builder.build(&source, &[], &mut cache);
    if let Some(diagnostic) = result.diagnostics.first() {
        return Err(format!("{diagnostic:?}"));
    }
    result.result.map(|root| root.value).map_err(|e| format!("{:?}", e))
}

pub use language_macro::json;

// pretty-print is always available through `data-text-pretty`
// pub use crate::lsp::formatter::JsonFormatter;

pub use lexer::token_type::JsonTokenType;
pub use parser::element_type::JsonElementType;

#[cfg(test)]
mod parse_tests {
    use super::*;

    #[test]
    fn parse_object_keys_and_nested_values() {
        let root = parse(r#"{"name":"vmz","nested":{"ok":true},"items":[1,"a"]}"#).unwrap();
        assert_eq!(root.get("name").and_then(JsonValueNode::as_str), Some("vmz"));
        assert_eq!(root.get("nested").and_then(|nested| nested.get("ok")).and_then(JsonValueNode::as_bool), Some(true));
        let items = root.get("items").and_then(JsonValueNode::as_array).expect("items array");
        assert_eq!(items.elements.len(), 2);
        assert_eq!(items.elements[0].as_f64(), Some(1.0));
        assert_eq!(items.elements[1].as_str(), Some("a"));
    }

    #[test]
    fn parse_decodes_json_string_escapes() {
        let root = parse(r#"{"text":"a\"b\\c\n\u4e2d\uD83D\uDE00"}"#).unwrap();
        assert_eq!(root.get("text").and_then(JsonValueNode::as_str), Some("a\"b\\c\n中😀"));
        let rendered = root.to_string();
        let reparsed = parse(&rendered).unwrap();
        assert_eq!(reparsed.get("text").and_then(JsonValueNode::as_str), Some("a\"b\\c\n中😀"));
    }
}
