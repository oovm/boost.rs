#![doc = include_str!("readme.md")]
use crate::lsp::RLanguageService;
use language_server::MemoryVfs;

pub async fn serve_r_mcp(vfs: MemoryVfs) {
    let service = RLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);
    server.run_stdio().await.unwrap()
}
