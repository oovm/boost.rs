#![doc = include_str!("readme.md")]
use crate::lsp::NixLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for Nix semantics (Stdio).
pub async fn serve_nix_mcp(vfs: MemoryVfs) {
    let service = NixLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
