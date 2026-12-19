#![doc = include_str!("readme.md")]
use crate::lsp::RegexLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for Regex semantics (Stdio).
pub async fn serve_regex_mcp(vfs: MemoryVfs) {
    let service = RegexLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
