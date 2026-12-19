#![doc = include_str!("readme.md")]
use crate::lsp::AdaLanguageService;
use language_server::MemoryVfs;

/// Starts MCP service for Ada language
pub async fn serve_ada_mcp(vfs: MemoryVfs) {
    let service = AdaLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);
    server.run_stdio().await.unwrap()
}
