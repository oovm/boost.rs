#![doc = include_str!("readme.md")]
use crate::lsp::TwigLanguageService;
use language_mcp::McpServer;
use language_server::MemoryVfs;

/// Starts the Twig MCP service
pub async fn serve_twig_mcp(vfs: MemoryVfs) {
    let service = TwigLanguageService::new(vfs);
    let server = McpServer::new(service);
    server.run_stdio().await.unwrap()
}
