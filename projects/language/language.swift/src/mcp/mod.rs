#![doc = include_str!("readme.md")]
use crate::lsp::SwiftLanguageService;
use language_server::MemoryVfs;

pub async fn serve_swift_mcp(vfs: MemoryVfs) {
    let service = SwiftLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);
    server.run_stdio().await.unwrap()
}
