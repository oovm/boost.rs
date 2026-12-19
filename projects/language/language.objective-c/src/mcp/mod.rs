#![doc = include_str!("readme.md")]
use crate::lsp::ObjectiveCLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for Objective-C semantics (Stdio).
pub async fn serve_objective_c_mcp(vfs: MemoryVfs) {
    let service = ObjectiveCLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
