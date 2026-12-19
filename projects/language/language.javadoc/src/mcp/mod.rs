#![doc = include_str!("readme.md")]
use crate::lsp::JavadocLanguageService;
use language_server::MemoryVfs;

/// Starts the MCP server (Stdio) for Javadoc semantics.
pub async fn serve_javadoc_mcp(vfs: MemoryVfs) {
    {
        let service = JavadocLanguageService::new(vfs);
        let server = language_mcp::McpServer::new(service);

        server.run_stdio().await.unwrap()
    }
}
