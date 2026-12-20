#![doc = include_str!("readme.md")]
#![feature(new_range_api)]
#![warn(missing_docs)]

/// AST module.
pub mod ast;
/// Builder module.
pub mod builder;
/// 数据表示层桥接：AST 与 `DataValue` 互转及 TOML 文本读写。
pub mod data;
/// Syntax kind module.
/// Language configuration module.
pub mod language;
/// Lexer module.
pub mod lexer;

/// Parser module.
pub mod parser;

pub use crate::{
    ast::TomlRoot,
    builder::TomlBuilder,
    data::{parse_data, to_data, to_toml_string},
    language::TomlLanguage,
    lexer::{TomlLexer, token_type::TomlTokenKind as TomlSyntaxKind},
    parser::{TomlParser, parse, parse_with_config},
};
pub use data_text_core::{Builder, TokenType};

pub use crate::parser::element_type::TomlElementType as ElementType;
