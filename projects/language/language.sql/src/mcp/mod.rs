#![doc = include_str!("readme.md")]
use crate::lsp::SqlLanguageService;
use language_server::MemoryVfs;

/// Starts an MCP (Model Context Protocol) server for SQL.
pub async fn serve_sql_mcp(vfs: MemoryVfs) {
    let service = SqlLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);
    server.run_stdio().await.unwrap()
}
