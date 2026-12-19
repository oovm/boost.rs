#![doc = include_str!("readme.md")]
use crate::lsp::RbqLanguageService;
use language_server::MemoryVfs;

/// Serves RBQ MCP service.
pub async fn serve_rbq_mcp(vfs: MemoryVfs) {
    let service = RbqLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
