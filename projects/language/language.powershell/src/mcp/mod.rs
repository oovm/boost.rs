#![doc = include_str!("readme.md")]
use crate::lsp::PowerShellLanguageService;
use language_server::MemoryVfs;

/// Serves the PowerShell MCP (Model Context Protocol) server.
pub async fn serve_powershell_mcp(vfs: MemoryVfs) {
    let service = PowerShellLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);
    server.run_stdio().await.unwrap()
}
