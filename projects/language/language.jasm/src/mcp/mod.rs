#![doc = include_str!("readme.md")]
use crate::lsp::JasmLanguageService;
use language_server::MemoryVfs;

/// Serves the Jasm MCP service.
pub async fn serve_jasm_mcp(vfs: MemoryVfs) {
    let service = JasmLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);
    server.run_stdio().await.unwrap()
}
