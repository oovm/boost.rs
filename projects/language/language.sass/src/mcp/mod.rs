#![doc = include_str!("readme.md")]
use crate::lsp::SassLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for Sass semantics (Stdio).
pub async fn serve_sass_mcp(vfs: MemoryVfs) {
    let service = SassLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
