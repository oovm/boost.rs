#![doc = include_str!("readme.md")]
use crate::lsp::TypstLanguageService;
use language_server::MemoryVfs;

/// Starts the Typst MCP server (Stdio).
pub async fn serve_typst_mcp(vfs: MemoryVfs) {
    let service = TypstLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);
    server.run_stdio().await.unwrap()
}
