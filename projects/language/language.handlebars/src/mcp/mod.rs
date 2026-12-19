#![doc = include_str!("readme.md")]
use crate::lsp::HandlebarsLanguageService;
use language_server::MemoryVfs;

/// Starts an MCP server for Handlebars semantics (Stdio).
#[cfg(feature = "io-std")]
pub async fn serve_handlebars_mcp(vfs: MemoryVfs) {
    let service = HandlebarsLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);
    server.run_stdio().await.unwrap()
}
