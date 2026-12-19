#![doc = include_str!("readme.md")]
use crate::lsp::IdlLanguageService;
use language_server::MemoryVfs;

pub async fn serve_idl_mcp(vfs: MemoryVfs) {
    let service = IdlLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);
    server.run_stdio().await.unwrap()
}
