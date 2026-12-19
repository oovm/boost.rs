#![doc = include_str!("readme.md")]
use crate::lsp::LuaLanguageService;
use language_server::MemoryVfs;

/// Starts the MCP server for Lua semantics (Stdio).
pub async fn serve_lua_mcp(vfs: MemoryVfs) {
    let service = LuaLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);
    server.run_stdio().await.unwrap()
}
