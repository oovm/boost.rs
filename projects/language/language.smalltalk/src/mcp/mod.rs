#![doc = include_str!("readme.md")]
use crate::lsp::SmalltalkLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for Smalltalk semantics (Stdio).
pub async fn serve_smalltalk_mcp(vfs: MemoryVfs) {
    let service = SmalltalkLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
