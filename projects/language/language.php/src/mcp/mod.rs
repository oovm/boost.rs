#![doc = include_str!("readme.md")]
use crate::lsp::PhpLanguageService;
use language_server::MemoryVfs;

/// PHP MCP server implementation.
///
/// This module provides integration with the Model Context Protocol (MCP)
/// for PHP language services.
pub async fn serve_php_mcp(vfs: MemoryVfs) {
    let service = PhpLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);
    server.run_stdio().await.unwrap()
}
