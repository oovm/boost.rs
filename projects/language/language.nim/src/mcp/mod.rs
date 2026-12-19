#![doc = include_str!("readme.md")]
use crate::lsp::NimLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for Nim semantics (Stdio).
pub async fn serve_nim_mcp(vfs: MemoryVfs) {
    let service = NimLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
