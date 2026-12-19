#![doc = include_str!("readme.md")]
use crate::lsp::OCamlLanguageService;
use language_server::MemoryVfs;

/// Start an MCP server for OCaml semantics (Stdio).
pub async fn serve_ocaml_mcp(vfs: MemoryVfs) {
    let service = OCamlLanguageService::new(vfs);
    let server = language_mcp::McpServer::new(service);

    server.run_stdio().await.unwrap()
}
