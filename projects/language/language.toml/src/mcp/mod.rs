#![doc = include_str!("readme.md")]
use crate::lsp::TomlLanguageService;
use language_server::MemoryVfs;

/// Starts the MCP server (Stdio) for TOML semantics.
pub async fn serve_toml_mcp(vfs: MemoryVfs) {
    let service = TomlLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
