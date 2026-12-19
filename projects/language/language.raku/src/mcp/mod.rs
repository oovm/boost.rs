#![doc = include_str!("readme.md")]
use crate::lsp::RakuLanguageService;
use language_server::MemoryVfs;

/// Starts an MCP server (Stdio) for Raku semantics.
pub async fn serve_raku_mcp(vfs: MemoryVfs) {
    let service = RakuLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
