#![doc = include_str!("readme.md")]
use crate::lsp::AplLanguageService;
use language_server::MemoryVfs;

/// Serves the APL MCP (Model Context Protocol) server.
pub async fn serve_apl_mcp(vfs: MemoryVfs) {
    let service = AplLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);
    server.run_stdio().await.unwrap()
}
