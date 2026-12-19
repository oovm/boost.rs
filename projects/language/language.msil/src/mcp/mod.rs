#![doc = include_str!("readme.md")]
use crate::lsp::MsilLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for MSIL semantics (Stdio).
pub async fn serve_msil_mcp(vfs: MemoryVfs) {
    let service = MsilLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
