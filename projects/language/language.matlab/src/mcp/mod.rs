#![doc = include_str!("readme.md")]
use crate::lsp::MatlabLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for MATLAB semantics (Stdio).
pub async fn serve_matlab_mcp(vfs: MemoryVfs) {
    let service = MatlabLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
