#![doc = include_str!("readme.md")]
#![feature(new_range_api)]
#![warn(missing_docs)]

/// Lua-owned compiler semantic model.
pub mod compiler;
#[cfg(feature = "native-lane")]
pub mod native;
/// lsp module.
pub mod lsp;
/// mcp module.
pub mod mcp;
pub use crate::lsp::highlighter::LuaHighlighter;
pub use crate::lsp::LuaLanguageService;
pub use crate::mcp::serve_lua_mcp;
