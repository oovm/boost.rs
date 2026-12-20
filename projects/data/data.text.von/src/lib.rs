#![doc = include_str!("readme.md")]
#![feature(new_range_api)]
#![warn(missing_docs)]

extern crate alloc;

/// AST module.
pub mod ast;
/// Builder module.
pub mod builder;
/// Language configuration module.
pub mod language;
/// Lexer module.
pub mod lexer;
/// AST pretty printer（`AsDocument` → `Document` → text）。
pub mod printer;

pub mod parser;

pub use crate::{
    ast::VonValue as VonValueNode,
    builder::VonBuilder,
    language::{VonLanguage, VonValue},
    lexer::VonLexer,
    parser::VonParser,
};

#[cfg(feature = "serde")]
pub use crate::language::{from_str, to_string, to_string_indented};
pub use crate::language::data::{
    from_str_data, parse_data, to_string_data, to_string_indented_data, von_value_from_data, von_value_to_data,
};

/// Parses a Von string into a `VonValueNode`.
pub fn parse(von: &str) -> Result<VonValueNode, String> {
    use data_text_core::{Builder, parser::session::ParseSession, source::SourceText};
    let language = VonLanguage::default();
    let builder = VonBuilder::new(&language);
    let source = SourceText::new(von.to_string());
    let mut cache = ParseSession::default();
    let result = builder.build(&source, &[], &mut cache);
    result.result.map(|root| root.value).map_err(|e| format!("{:?}", e))
}

pub use lexer::token_type::VonTokenType;
pub use parser::element_type::VonElementType;
