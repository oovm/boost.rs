#![doc = include_str!("readme.md")]
use crate::lsp::PythonLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for Python semantics (Stdio).
pub async fn serve_python_mcp(vfs: MemoryVfs) {
    let service = PythonLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
