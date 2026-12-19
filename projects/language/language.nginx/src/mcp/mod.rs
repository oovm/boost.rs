#![doc = include_str!("readme.md")]
use crate::lsp::NginxLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for Nginx semantics (Stdio).
pub async fn serve_nginx_mcp(vfs: MemoryVfs) {
    let service = NginxLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
