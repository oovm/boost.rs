#![doc = include_str!("readme.md")]
use crate::lsp::TclLanguageService;
use language_server::MemoryVfs;

/// Starts the MCP server (Stdio) for Tcl semantics.
pub async fn serve_tcl_mcp(vfs: MemoryVfs) {
    let service = TclLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
