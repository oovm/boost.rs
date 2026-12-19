#![doc = include_str!("readme.md")]
use crate::lsp::ScalaLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for Scala semantics (Stdio).
pub async fn serve_scala_mcp(vfs: MemoryVfs) {
    let service = ScalaLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
