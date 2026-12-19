#![doc = include_str!("readme.md")]
use crate::lsp::JavaScriptLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for JavaScript semantics (Stdio).
pub async fn serve_javascript_mcp(vfs: MemoryVfs) {
    let service = JavaScriptLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
