#![doc = include_str!("readme.md")]
use crate::lsp::TailwindLanguageService;
use language_server::MemoryVfs;

/// Starts the MCP server (Stdio) for Tailwind semantics.
pub async fn serve_tailwind_mcp(vfs: MemoryVfs) {
    let service = TailwindLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);
    server.run_stdio().await.unwrap()
}
