#![doc = include_str!("readme.md")]
use crate::lsp::EjsLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for EJS semantics (Stdio).
pub async fn serve_ejs_mcp(vfs: MemoryVfs) {
    let service = EjsLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
