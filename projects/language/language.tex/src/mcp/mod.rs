#![doc = include_str!("readme.md")]
use crate::lsp::TexLanguageService;
use language_server::MemoryVfs;

/// Starts the TeX MCP server
pub async fn serve_tex_mcp(vfs: MemoryVfs) {
    let service = TexLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);
    server.run_stdio().await.unwrap()
}
