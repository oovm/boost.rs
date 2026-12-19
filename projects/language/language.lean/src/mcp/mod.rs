#![doc = include_str!("readme.md")]
use crate::lsp::LeanLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for Lean semantics (Stdio).
pub async fn serve_lean_mcp(_vfs: MemoryVfs) {
    let service = LeanLanguageService::new(data_text_lean::language::LeanLanguage::default());
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
