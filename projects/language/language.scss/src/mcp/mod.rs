#![doc = include_str!("readme.md")]
use crate::lsp::ScssLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for SCSS semantics (Stdio).
pub async fn serve_scss_mcp(vfs: MemoryVfs) {
    let service = ScssLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
