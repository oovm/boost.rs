#![doc = include_str!("readme.md")]
use crate::lsp::JuliaLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for Julia semantics (Stdio).
pub async fn serve_julia_mcp(vfs: MemoryVfs) {
    let service = JuliaLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
