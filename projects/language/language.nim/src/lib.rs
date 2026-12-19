#![doc = include_str!("readme.md")]
#![warn(missing_docs)]

/// lsp module.
pub mod lsp;
/// mcp module.
pub mod mcp;
pub use crate::{
    lsp::{NimLanguageService, highlighter::NimHighlighter},
    mcp::serve_nim_mcp,
};
