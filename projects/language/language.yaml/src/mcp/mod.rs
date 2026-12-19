#![doc = include_str!("readme.md")]
use crate::lsp::YamlLanguageService;
use language_mcp::McpServer;
use language_server::MemoryVfs;

/// Start an MCP server for YAML semantics (Stdio).
pub async fn serve_yaml_mcp(vfs: MemoryVfs) {
    let service = YamlLanguageService::new(vfs);
    let server = McpServer::new(service);

    server.run_stdio().await.unwrap()
}
