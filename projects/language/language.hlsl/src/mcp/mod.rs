#![doc = include_str!("readme.md")]
use crate::lsp::HlslLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for HLSL semantics (Stdio).
pub async fn serve_hlsl_mcp(vfs: MemoryVfs) {
    let service = HlslLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
