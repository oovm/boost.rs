#![doc = include_str!("readme.md")]
use crate::lsp::JsonLanguageService;
use language_server::MemoryVfs;

/// Starts the MCP server for JSON semantics (Stdio).
pub async fn serve_json_mcp(vfs: MemoryVfs) {
    let service = JsonLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
