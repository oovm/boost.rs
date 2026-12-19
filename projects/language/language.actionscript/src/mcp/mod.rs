#![doc = include_str!("readme.md")]

use crate::lsp::ActionScriptLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for ActionScript semantics (Stdio).
pub async fn serve_actionscript_mcp(vfs: MemoryVfs) {
    let service = ActionScriptLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
