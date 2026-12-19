#![doc = include_str!("readme.md")]
use language_server::MemoryVfs;

#[cfg(feature = "io-std")]
use crate::lsp::OrgModeLanguageService;

/// Start an MCP server for Org-mode semantics (Stdio).
#[cfg(feature = "io-std")]
pub async fn serve_org_mode_mcp(vfs: MemoryVfs) {
    let service = OrgModeLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}

/// Start an MCP server for Org-mode semantics (Stdio).
#[cfg(not(feature = "io-std"))]
pub async fn serve_org_mode_mcp(_vfs: MemoryVfs) {
    panic!("MCP server requires io-std feature")
}
