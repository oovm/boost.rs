#![doc = include_str!("readme.md")]
use crate::lsp::KokaLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for Koka semantics (Stdio).
pub async fn serve_koka_mcp(_vfs: MemoryVfs) {
    let service = KokaLanguageService::new(data_text_koka::language::KokaLanguage::default());
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
