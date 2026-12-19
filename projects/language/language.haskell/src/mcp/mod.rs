#![doc = include_str!("readme.md")]
use crate::lsp::HaskellLanguageService;
use language_server::MemoryVfs;

/// Serves the Haskell Model Context Protocol (MCP) server.
pub async fn serve_haskell_mcp(vfs: MemoryVfs) {
    let service = HaskellLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);
    server.run_stdio().await.unwrap()
}
