#![doc = include_str!("readme.md")]
use crate::lsp::GoLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for Go semantics (Stdio).
pub async fn serve_go_mcp(vfs: MemoryVfs) {
    let service = GoLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
