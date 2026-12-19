#![doc = include_str!("readme.md")]
use crate::lsp::RhombusLanguageService;
use language_mcp::McpServer;
use language_server::MemoryVfs;

/// Start an MCP server for Rhombus semantics (Stdio).
pub async fn serve_rhombus_mcp(vfs: MemoryVfs) {
    let service = RhombusLanguageService::new(vfs);
    let server = McpServer::new(service);

    server.run_stdio().await.unwrap()
}
