#![doc = include_str!("readme.md")]
use crate::lsp::VampireLanguageService;
use language_server::MemoryVfs;

/// Starts the Vampire MCP service
pub async fn serve_vampire_mcp(vfs: MemoryVfs) {
    let service = VampireLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);
    server.run_stdio().await.unwrap()
}
