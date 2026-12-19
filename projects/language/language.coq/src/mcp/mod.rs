#![doc = include_str!("readme.md")]
use crate::lsp::CoqLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for Coq semantics (Stdio).
pub async fn serve_coq_mcp(vfs: MemoryVfs) {
    let service = CoqLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
