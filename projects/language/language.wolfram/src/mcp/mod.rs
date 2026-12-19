#![doc = include_str!("readme.md")]
use crate::lsp::WolframLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for Wolfram semantics (Stdio).
pub async fn serve_wolfram_mcp(vfs: MemoryVfs) {
    let service = WolframLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
