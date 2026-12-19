#![doc = include_str!("readme.md")]
use crate::lsp::SchemeLanguageService;
use language_mcp::McpServer;
use language_server::MemoryVfs;

/// Start an MCP server for Scheme semantics (Stdio).
pub async fn serve_scheme_mcp(vfs: MemoryVfs) {
    let service = SchemeLanguageService::new(vfs);
    let server = McpServer::new(service);

    server.run_stdio().await.unwrap()
}
