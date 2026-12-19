#![doc = include_str!("readme.md")]
use crate::lsp::ValaLanguageService;
use language_server::MemoryVfs;

/// Starts the Vala MCP service.
pub async fn serve_vala_mcp(vfs: MemoryVfs) {
    let service = ValaLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);
    server.run_stdio().await.unwrap()
}
