#![feature(new_range_api)]
#![warn(missing_docs)]
#![doc = include_str!("readme.md")]

use data_text_core::Range;
use language_server::service::LanguageService;
#[cfg(feature = "serde")]
use serde_json::Value as JsonValueNode;
#[cfg(feature = "serde")]
use serde_json::json;
use core::{
    future::Future,
    pin::pin,
    task::{Context, Poll, Waker},
};
use std::io::{BufRead, BufReader, BufWriter, Write, stdin, stdout};
use std::sync::Arc;
use std::task::Wake;
use std::thread;

pub use language_semantic_search::{NoSemanticSearch, SemanticSearch};

struct ThreadWaker(thread::Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// 阻塞推进一个 future 直到就绪。
///
/// MCP 的语言服务实现都是立即完成的计算型 future；此执行器在遇到 `Pending` 时
/// 挂起当前线程，等待 future 保存的 waker 唤起，不引入异步运行时依赖。
pub fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::from(Arc::new(ThreadWaker(thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => return output,
            Poll::Pending => thread::park(),
        }
    }
}

/// Represents a JSON-RPC 2.0 request.
///
/// This structure follows the JSON-RPC 2.0 specification for requests,
/// which must include a method and unique ID.
#[derive(Debug)]
#[cfg(feature = "serde")]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct JsonRpcRequest {
    /// The JSON-RPC version (must be "2.0").
    pub jsonrpc: String,
    /// The unique identifier for the request, used to match responses.
    pub id: JsonValueNode,
    /// The method name to be invoked on the server.
    pub method: String,
    /// The parameters for the method, if any, as a JSON object or array.
    pub params: Option<JsonValueNode>,
}

#[cfg(feature = "serde")]
impl JsonRpcRequest {
    /// Parses a JSON string into a `JsonRpcRequest`.
    ///
    /// # Errors
    ///
    /// Returns an error string if the JSON is malformed or does not
    /// conform to the `JsonRpcRequest` structure.
    pub fn from_json(json_str: &str) -> Result<Self, String> {
        serde_json::from_str(json_str).map_err(|e| e.to_string())
    }
}

/// Represents a JSON-RPC 2.0 response.
///
/// This structure follows the JSON-RPC 2.0 specification for responses,
/// which must include the ID of the corresponding request.
#[derive(Debug)]
#[cfg(feature = "serde")]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct JsonRpcResponse {
    /// The JSON-RPC version (must be "2.0").
    pub jsonrpc: String,
    /// The unique identifier corresponding to the original request.
    pub id: JsonValueNode,
    /// The successful result of the request, if any.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub result: Option<JsonValueNode>,
    /// The error details if the request failed.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub error: Option<JsonRpcError>,
}

#[cfg(feature = "serde")]
impl JsonRpcResponse {
    /// Serializes the response to a JSON string.
    ///
    /// Returns a string representation of the response. If serialization
    /// fails (which should not happen with valid data), returns "{}".
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }
}

/// Error information for a JSON-RPC response.
///
/// This structure is used in `JsonRpcResponse` when a request fails.
#[derive(Debug)]
#[cfg(feature = "serde")]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct JsonRpcError {
    /// The numeric error code.
    pub code: i32,
    /// A short, human-readable summary of the error.
    pub message: String,
    /// Additional error data, if any, providing more context.
    #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
    pub data: Option<JsonValueNode>,
}

/// Represents a JSON-RPC 2.0 notification.
///
/// Notifications are like requests but do not have an ID and do not
/// expect a response from the server.
#[derive(Debug)]
#[cfg(feature = "serde")]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct JsonRpcNotification {
    /// The JSON-RPC version (must be "2.0").
    pub jsonrpc: String,
    /// The method name to be invoked.
    pub method: String,
    /// The parameters for the method, if any.
    pub params: Option<JsonValueNode>,
}

#[cfg(feature = "serde")]
impl JsonRpcNotification {
    /// Parses a JSON string into a `JsonRpcNotification`.
    ///
    /// # Errors
    ///
    /// Returns an error string if the JSON is malformed or does not
    /// conform to the `JsonRpcNotification` structure.
    pub fn from_json(json_str: &str) -> Result<Self, String> {
        serde_json::from_str(json_str).map_err(|e| e.to_string())
    }
}

#[cfg(feature = "serde")]
fn uri_of(args: &JsonValueNode) -> Result<&str, String> {
    args.get("uri").and_then(|v| v.as_str()).ok_or_else(|| "Missing uri".to_string())
}

#[cfg(feature = "serde")]
fn offset_of(args: &JsonValueNode) -> Result<usize, String> {
    args.get("offset").and_then(|v| v.as_u64()).ok_or_else(|| "Missing offset".to_string()).map(|offset| offset as usize)
}

/// Projects a language-service result to protocol JSON without reshaping it.
#[cfg(feature = "serde")]
fn to_json<T: serde::Serialize>(value: T) -> Result<JsonValueNode, String> {
    serde_json::to_value(value).map_err(|e| e.to_string())
}

/// A generic MCP server that wraps a `data.text` language service.
///
/// The `McpServer` provides an interface for LLMs to interact with `data.text`
/// language services using the Model Context Protocol. It supports
/// standard LSP-like features like hover, definitions, and diagnostics,
/// as well as semantic search.
///
/// # Type Parameters
///
/// * `S`: The underlying language service implementation.
/// * `E`: The semantic search engine implementation (defaults to `NoSemanticSearch`).
pub struct McpServer<S: LanguageService, E: SemanticSearch = NoSemanticSearch> {
    /// The language service that provides language-specific features.
    pub service: Arc<S>,
    /// The semantic search engine for code indexing and search.
    pub searcher: Option<Arc<E>>,
}

impl<S: LanguageService + 'static> McpServer<S, NoSemanticSearch>
where
    S::Vfs: data_text_core::vfs::DocumentSession,
{
    /// Creates a new `McpServer` wrapping the given language service.
    pub fn new(service: S) -> Self {
        Self { service: Arc::new(service), searcher: None }
    }

    /// Creates a new `McpServer` wrapping the given language service and searcher.
    pub fn new_with_searcher(service: S, searcher: Arc<NoSemanticSearch>) -> Self {
        Self { service: Arc::new(service), searcher: Some(searcher) }
    }
}

impl<S: LanguageService + 'static, E: SemanticSearch + 'static> McpServer<S, E>
where
    S::Vfs: data_text_core::vfs::DocumentSession,
{
    /// Adds a semantic searcher to the MCP server.
    ///
    /// Returns a new `McpServer` instance with the searcher configured.
    pub fn with_searcher<NewE: SemanticSearch>(self, searcher: NewE) -> McpServer<S, NewE> {
        McpServer { service: self.service, searcher: Some(Arc::new(searcher)) }
    }
}

#[cfg(feature = "serde")]
impl<S: LanguageService + 'static, E: SemanticSearch + 'static> McpServer<S, E>
where
    S::Vfs: data_text_core::vfs::DocumentSession,
{
    /// Runs the MCP server on the given input and output streams.
    ///
    /// This method continuously reads JSON-RPC messages from `reader`,
    /// processes them, and writes responses to `writer`.
    ///
    /// # Errors
    ///
    /// Returns an error string if I/O fails or if there are unrecoverable
    /// processing errors.
    pub fn run<R, W>(&self, mut reader: R, mut writer: W) -> Result<(), String>
    where
        R: BufRead,
        W: Write,
    {
        let mut line = String::new();

        while reader.read_line(&mut line).map_err(|e| e.to_string())? > 0 {
            let input = line.trim();
            if input.is_empty() {
                line.clear();
                continue;
            }

            if let Ok(request) = JsonRpcRequest::from_json(input) {
                let response = block_on(self.handle_request(request));
                let response_json = response.to_json();
                writer.write_all(response_json.as_bytes()).map_err(|e| e.to_string())?;
                writer.write_all(b"\n").map_err(|e| e.to_string())?;
                writer.flush().map_err(|e| e.to_string())?;
            }
            else if let Ok(notification) = JsonRpcNotification::from_json(input) {
                block_on(self.handle_notification(notification));
            }

            line.clear()
        }

        Ok(())
    }

    /// Runs the MCP server over process stdin/stdout.
    ///
    /// 语言 crate 通过此入口驱动标准输入输出，不直接依赖任何异步 IO 类型。
    pub async fn run_stdio(&self) -> Result<(), String> {
        let reader = BufReader::new(stdin());
        let mut writer = BufWriter::new(stdout());
        self.run(reader, &mut writer)
    }

    /// Handles an incoming JSON-RPC request and returns a response.
    ///
    /// This method routes the request to the appropriate handler based
    /// on the method name. It supports:
    ///
    /// - `initialize`: Initializes the MCP server and returns capabilities.
    /// - `tools/list`: Returns a list of available tools defined in `tools.json`.
    /// - `tools/call`: Executes a tool call (e.g., hover, definition, search).
    ///
    /// Any other method will return a "Method not found" error (-32601).
    pub async fn handle_request(&self, request: JsonRpcRequest) -> JsonRpcResponse {
        match request.method.as_str() {
            "initialize" => JsonRpcResponse {
                jsonrpc: "2.0".to_string(),
                id: request.id,
                result: Some(json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {
                        "tools": {
                            "listChanged": false
                        }
                    },
                    "serverInfo": {
                        "name": "language-mcp",
                        "version": "0.0.1"
                    }
                })),
                error: None,
            },
            "tools/list" => {
                let tools_str = include_str!("tools.json");
                let tools: JsonValueNode = serde_json::from_str(tools_str).unwrap();
                JsonRpcResponse {
                    jsonrpc: "2.0".to_string(),
                    id: request.id,
                    result: Some(json!({
                        "tools": tools
                    })),
                    error: None,
                }
            }
            "tools/call" => {
                let params = request.params.unwrap_or(json!(null));
                let name = params.get("name").and_then(|v| v.as_str()).unwrap_or_default();
                let args = params.get("arguments").cloned().unwrap_or(json!(null));

                match self.handle_tool_call(name, args).await {
                    Ok(result) => JsonRpcResponse {
                        jsonrpc: "2.0".to_string(),
                        id: request.id,
                        result: Some(json!({
                            "content": [
                                {
                                    "type": "text",
                                    "text": result.to_string()
                                }
                            ]
                        })),
                        error: None,
                    },
                    Err(e) => JsonRpcResponse {
                        jsonrpc: "2.0".to_string(),
                        id: request.id,
                        result: None,
                        error: Some(JsonRpcError { code: -32000, message: e, data: None }),
                    },
                }
            }
            _ => JsonRpcResponse {
                jsonrpc: "2.0".to_string(),
                id: request.id,
                result: None,
                error: Some(JsonRpcError { code: -32601, message: format!("Method not found: {}", request.method), data: None }),
            },
        }
    }

    /// Handles a single JSON-RPC notification.
    ///
    /// Notifications are fire-and-forget messages that do not require a response.
    /// Common notifications include:
    ///
    /// - `initialized`: Sent by the client after receiving the initialize response.
    /// - `$/cancelRequest`: Sent by the client to cancel a pending request.
    ///
    /// Currently, these are acknowledged but no specific logic is performed.
    pub async fn handle_notification(&self, _notification: JsonRpcNotification) {
        // Implementation for handling notifications can be added here
    }

    /// Handles a tool call from the MCP client and dispatches it to the service.
    ///
    /// This is the primary entry point for LLMs to use the language features.
    /// It supports standard LSP features and semantic search.
    ///
    /// # Arguments
    ///
    /// * `name` - The name of the tool to call (e.g., "hover", "semantic_search").
    /// * `args` - JSON arguments for the tool, typically containing `uri` and `offset`.
    ///
    /// # Returns
    ///
    /// Returns a `Result` containing the JSON result of the tool call or an error message.
    ///
    /// # Supported Tools
    ///
    /// - `hover`: Returns markdown or plaintext documentation for the symbol at the given position.
    /// - `definition`: Finds the definition location for the symbol at the given position.
    /// - `references`: Finds all references to the symbol at the given position.
    /// - `diagnostics`: Returns a list of errors and warnings for the specified file.
    /// - `completion`: Provides code completion suggestions for the current cursor position.
    /// - `symbols`: Lists all document symbols (classes, functions, etc.) in a file.
    /// - `set_file_content`: Writes the given content into the service VFS.
    /// - `search` / `semantic_search`: Performs a vector-based search over the indexed codebase.
    pub async fn handle_tool_call(&self, name: &str, args: JsonValueNode) -> Result<JsonValueNode, String> {
        match name {
            "hover" => {
                let uri = uri_of(&args)?;
                let offset = offset_of(&args)?;

                let hover = self.service.hover(uri, Range { start: offset, end: offset }).await;
                Ok(json!(hover.map(|h| h.contents).unwrap_or_default()))
            }
            "symbols" => {
                let uri = uri_of(&args)?;
                to_json(self.service.document_symbols(uri).await)
            }
            "definition" => {
                let uri = uri_of(&args)?;
                let offset = offset_of(&args)?;

                to_json(self.service.definition(uri, Range { start: offset, end: offset }).await)
            }
            "references" => {
                let uri = uri_of(&args)?;
                let offset = offset_of(&args)?;

                to_json(self.service.references(uri, Range { start: offset, end: offset }).await)
            }
            "diagnostics" => {
                let uri = uri_of(&args)?;
                to_json(self.service.diagnostics(uri).await)
            }
            "completion" => {
                let uri = uri_of(&args)?;
                let offset = offset_of(&args)?;
                to_json(self.service.completion(uri, offset).await)
            }
            "set_file_content" => {
                let uri = uri_of(&args)?;
                let content = args.get("content").and_then(|v| v.as_str()).ok_or("Missing content")?;
                if self.service.source_for_uri(uri).is_some() {
                    self.service.did_change(uri, content).await;
                }
                else {
                    self.service.did_open(uri, content).await;
                }
                Ok(json!({ "uri": uri, "bytes": content.len() }))
            }
            "search" | "semantic_search" => {
                let searcher = self.searcher.as_ref().ok_or("Semantic search is not enabled")?;
                let query = args.get("query").and_then(|v| v.as_str()).ok_or("Missing query")?;
                let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(5) as usize;

                let results = searcher.search(query, limit).await.map_err(|e| e.to_string())?;
                Ok(json!(results))
            }
            _ => Err(format!("Unknown tool: {}", name)),
        }
    }
}
