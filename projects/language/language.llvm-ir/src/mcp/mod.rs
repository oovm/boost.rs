#![doc = include_str!("readme.md")]
use crate::lsp::LLirLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for LLVM IR semantics (Stdio).
pub async fn serve_llir_mcp(vfs: MemoryVfs) {
    let service = LLirLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
