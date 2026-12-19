#![doc = include_str!("readme.md")]

use crate::lsp::ProtobufLanguageService;
use language_server::MemoryVfs;

/// Starts an MCP server for the Protobuf language.
pub async fn serve_protobuf_mcp(vfs: MemoryVfs) {
    let service = ProtobufLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);
    server.run_stdio().await.unwrap()
}
