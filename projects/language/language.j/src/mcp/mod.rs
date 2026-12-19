#![doc = include_str!("readme.md")]
use crate::lsp::JLanguageService;
use language_server::MemoryVfs;

/// Starts the MCP server for the J language.
pub async fn serve_j_mcp(vfs: MemoryVfs) {
    let service = JLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);
    server.run_stdio().await.unwrap()
}
