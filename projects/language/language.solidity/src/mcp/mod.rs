#![doc = include_str!("readme.md")]
use crate::lsp::SolidityLanguageService;
use language_server::MemoryVfs;

/// Starts the Solidity MCP service.
pub async fn serve_solidity_mcp(vfs: MemoryVfs) {
    let service = SolidityLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);
    server.run_stdio().await.unwrap()
}
