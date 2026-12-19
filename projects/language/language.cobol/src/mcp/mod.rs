//! MCP support for COBOL.
use crate::lsp::CobolLanguageService;
use language_server::MemoryVfs;

/// Serves the COBOL Model Context Protocol (MCP) server.
pub async fn serve_cobol_mcp(vfs: MemoryVfs) {
    let service = CobolLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);
    server.run_stdio().await.unwrap()
}
