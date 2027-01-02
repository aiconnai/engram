//! MCP JSON-RPC protocol implementation

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};

use crate::error::{EngramError, Result};

/// MCP JSON-RPC request
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpRequest {
    pub jsonrpc: String,
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// MCP JSON-RPC response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpResponse {
    pub jsonrpc: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<McpError>,
}

/// MCP error object
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpError {
    pub code: i64,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl McpResponse {
    /// Create a success response
    pub fn success(id: Option<Value>, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: Some(result),
            error: None,
        }
    }

    /// Create an error response
    pub fn error(id: Option<Value>, code: i64, message: String) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: None,
            error: Some(McpError {
                code,
                message,
                data: None,
            }),
        }
    }

    /// Create error from EngramError
    pub fn from_error(id: Option<Value>, err: EngramError) -> Self {
        Self::error(id, err.code(), err.to_string())
    }
}

/// MCP Server handling stdio communication
pub struct McpServer<H>
where
    H: McpHandler,
{
    handler: H,
    /// Receiver for progress notifications emitted during handler execution.
    /// Drained after each `handle_request` call and written to stdout before
    /// the final response.
    progress_rx: std::sync::mpsc::Receiver<crate::mcp::progress::ProgressNotification>,
}

/// Trait for handling MCP requests
pub trait McpHandler: Send + Sync {
    fn handle_request(&self, request: McpRequest) -> McpResponse;

    /// Handle a request on behalf of the principal the transport authenticated.
    ///
    /// Authenticated transports (HTTP, gRPC) call this so the principal reaches
    /// tool dispatch and storage lookups. Required without a default body (ADR #2)
    /// so every handler explicitly decides how to enforce or forward the principal.
    fn handle_request_as(
        &self,
        request: McpRequest,
        principal: Option<crate::auth::TransportPrincipal>,
    ) -> McpResponse;
}

impl<T: McpHandler> McpHandler for std::sync::Arc<T> {
    fn handle_request(&self, request: McpRequest) -> McpResponse {
        (**self).handle_request(request)
    }

    fn handle_request_as(
        &self,
        request: McpRequest,
        principal: Option<crate::auth::TransportPrincipal>,
    ) -> McpResponse {
        (**self).handle_request_as(request, principal)
    }
}

impl<H: McpHandler> McpServer<H> {
    /// Create a new MCP server with a progress notification receiver.
    pub fn new(
        handler: H,
        progress_rx: std::sync::mpsc::Receiver<crate::mcp::progress::ProgressNotification>,
    ) -> Self {
        Self {
            handler,
            progress_rx,
        }
    }

    /// Run the server, reading from stdin and writing to stdout
    pub fn run(&self) -> Result<()> {
        let stdin = std::io::stdin();
        let stdout = std::io::stdout();
        let mut reader = BufReader::new(stdin.lock());
        let mut writer = stdout.lock();

        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) => break, // EOF
                Ok(_) => self.process_stdio_line(&line, &mut writer)?,
                Err(e) => {
                    tracing::error!("Error reading stdin: {}", e);
                    break;
                }
            }
        }

        Ok(())
    }

    /// Run the stdio JSON-RPC loop while polling `is_shutting_down` between
    /// requests so coordinated shutdown signals (e.g. `SIGINT`/`SIGTERM` in
    /// `TransportMode::Both`) cleanly terminate the loop without hanging on
    /// `stdin.read_line()` or abandoning an in-flight tool call.
    #[doc(hidden)]
    pub fn run_until_shutdown(&self, is_shutting_down: &(dyn Fn() -> bool + Sync)) -> Result<()> {
        let (tx, rx) = std::sync::mpsc::channel::<std::io::Result<String>>();
        std::thread::Builder::new()
            .name("engram-stdio-reader".to_string())
            .spawn(move || {
                let stdin = std::io::stdin();
                let mut reader = BufReader::new(stdin.lock());
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(_) => {
                            if tx.send(Ok(line)).is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(Err(e));
                            break;
                        }
                    }
                }
            })
            .map_err(|e| crate::error::EngramError::Internal(format!("stdio reader spawn: {e}")))?;

        let stdout = std::io::stdout();
        let mut writer = stdout.lock();

        loop {
            if is_shutting_down() {
                break;
            }
            match rx.recv_timeout(std::time::Duration::from_millis(50)) {
                Ok(Ok(line)) => self.process_stdio_line(&line, &mut writer)?,
                Ok(Err(e)) => {
                    tracing::error!("Error reading stdin: {}", e);
                    break;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }

        Ok(())
    }

    fn process_stdio_line<W: Write>(&self, line: &str, writer: &mut W) -> Result<()> {
        const MAX_STDIO_LINE_BYTES: usize = 16 * 1024 * 1024; // 16 MiB

        if line.len() > MAX_STDIO_LINE_BYTES {
            let response = McpResponse::error(
                None,
                -32600,
                format!("Request exceeds {} byte limit", MAX_STDIO_LINE_BYTES),
            );
            let response_json = serde_json::to_string(&response)?;
            writeln!(writer, "{}", response_json)?;
            writer.flush()?;
            return Ok(());
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Ok(());
        }

        match serde_json::from_str::<McpRequest>(trimmed) {
            Ok(request) => {
                // ADR #2: `tools/call` is always a request and MUST carry a non-null id.
                if request.method == methods::CALL_TOOL && request.id.is_none() {
                    let response = McpResponse::error(
                        None,
                        -32600,
                        "Invalid Request: tools/call requires a non-null id".to_string(),
                    );
                    let response_json = serde_json::to_string(&response)?;
                    writeln!(writer, "{}", response_json)?;
                    writer.flush()?;
                    return Ok(());
                }

                // Per JSON-RPC 2.0: notifications have no id and MUST NOT
                // produce a response. Process for side effects only.
                let is_notification = request.id.is_none();
                let response = self.handler.handle_request(request);

                // Drain any progress notifications emitted during handling.
                // These are written as interleaved JSON-RPC notifications
                // before the final response.
                while let Ok(progress) = self.progress_rx.try_recv() {
                    if let Ok(json) = serde_json::to_string(&progress) {
                        let _ = writeln!(writer, "{}", json);
                        let _ = writer.flush();
                    }
                }

                if is_notification {
                    return Ok(());
                }
                let response_json = serde_json::to_string(&response)?;
                writeln!(writer, "{}", response_json)?;
                writer.flush()?;
            }
            Err(e) => {
                let response = McpResponse::error(None, -32700, format!("Parse error: {}", e));
                let response_json = serde_json::to_string(&response)?;
                writeln!(writer, "{}", response_json)?;
                writer.flush()?;
            }
        }
        Ok(())
    }
}

/// Standard MCP methods
pub mod methods {
    pub const INITIALIZE: &str = "initialize";
    pub const INITIALIZED: &str = "notifications/initialized";
    pub const LIST_TOOLS: &str = "tools/list";
    pub const CALL_TOOL: &str = "tools/call";
    pub const LIST_RESOURCES: &str = "resources/list";
    pub const READ_RESOURCE: &str = "resources/read";
    pub const SUBSCRIBE_RESOURCE: &str = "resources/subscribe";
    pub const UNSUBSCRIBE_RESOURCE: &str = "resources/unsubscribe";
    pub const LIST_PROMPTS: &str = "prompts/list";
    pub const GET_PROMPT: &str = "prompts/get";
    /// Progress notification method (MCP 2025-11-25).
    pub const PROGRESS: &str = "notifications/progress";
    /// Resource updated notification method (MCP 2025-11-25).
    pub const NOTIFY_RESOURCE_UPDATED: &str = "notifications/resources/updated";
    /// Resource list changed notification method (MCP 2025-11-25).
    pub const NOTIFY_RESOURCE_LIST_CHANGED: &str = "notifications/resources/list_changed";
}

/// Current MCP protocol version supported by this server
pub const MCP_PROTOCOL_VERSION: &str = "2025-11-25";
/// Legacy MCP protocol version for backward compatibility
pub const MCP_PROTOCOL_VERSION_LEGACY: &str = "2024-11-05";

/// MCP tool annotations per MCP 2025-11-25 spec.
///
/// Hints about tool behavior — not security guarantees.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ToolAnnotations {
    /// If true, the tool does not modify any state.
    #[serde(rename = "readOnlyHint", skip_serializing_if = "Option::is_none")]
    pub read_only_hint: Option<bool>,

    /// If true, the tool may perform destructive / irreversible operations.
    #[serde(rename = "destructiveHint", skip_serializing_if = "Option::is_none")]
    pub destructive_hint: Option<bool>,

    /// If true, calling the tool multiple times with the same arguments produces
    /// the same result as calling it once.
    #[serde(rename = "idempotentHint", skip_serializing_if = "Option::is_none")]
    pub idempotent_hint: Option<bool>,

    /// If true, the tool may interact with an unbounded set of external entities
    /// (e.g., the filesystem, network).
    #[serde(rename = "openWorldHint", skip_serializing_if = "Option::is_none")]
    pub open_world_hint: Option<bool>,
}

impl ToolAnnotations {
    /// Read-only tool — does not modify state.
    pub const fn read_only() -> Self {
        Self {
            read_only_hint: Some(true),
            destructive_hint: None,
            idempotent_hint: None,
            open_world_hint: None,
        }
    }

    /// Destructive tool — may perform irreversible operations.
    pub const fn destructive() -> Self {
        Self {
            read_only_hint: None,
            destructive_hint: Some(true),
            idempotent_hint: None,
            open_world_hint: None,
        }
    }

    /// Idempotent tool — safe to call multiple times with the same args.
    pub const fn idempotent() -> Self {
        Self {
            read_only_hint: None,
            destructive_hint: None,
            idempotent_hint: Some(true),
            open_world_hint: None,
        }
    }

    /// Plain mutating tool — creates or updates state but not destructive.
    pub const fn mutating() -> Self {
        Self {
            read_only_hint: None,
            destructive_hint: None,
            idempotent_hint: None,
            open_world_hint: None,
        }
    }
}

/// MCP tool definition
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub annotations: Option<ToolAnnotations>,
}

/// MCP initialize result
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InitializeResult {
    #[serde(rename = "protocolVersion")]
    pub protocol_version: String,
    pub capabilities: ServerCapabilities,
    #[serde(rename = "serverInfo")]
    pub server_info: ServerInfo,
}

/// Server capabilities
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerCapabilities {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<ToolsCapability>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resources: Option<ResourceCapabilities>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompts: Option<PromptCapabilities>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolsCapability {
    #[serde(rename = "listChanged")]
    pub list_changed: bool,
}

/// Resource capabilities (MCP 2025-11-25)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceCapabilities {
    pub subscribe: bool,
    #[serde(rename = "listChanged")]
    pub list_changed: bool,
}

/// Prompt capabilities (MCP 2025-11-25)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptCapabilities {
    #[serde(rename = "listChanged")]
    pub list_changed: bool,
}

/// Server info
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerInfo {
    pub name: String,
    pub version: String,
}

impl Default for InitializeResult {
    fn default() -> Self {
        Self {
            protocol_version: MCP_PROTOCOL_VERSION.to_string(),
            capabilities: ServerCapabilities {
                tools: Some(ToolsCapability {
                    list_changed: false,
                }),
                resources: Some(ResourceCapabilities {
                    subscribe: true,
                    list_changed: true,
                }),
                prompts: Some(PromptCapabilities {
                    list_changed: false,
                }),
            },
            server_info: ServerInfo {
                name: "engram".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
            },
        }
    }
}

/// Notification sent when a subscribed resource's content has changed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceUpdatedNotification {
    pub jsonrpc: String,
    pub method: String,
    pub params: ResourceUpdatedParams,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceUpdatedParams {
    pub uri: String,
}

impl ResourceUpdatedNotification {
    pub fn new(uri: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            method: methods::NOTIFY_RESOURCE_UPDATED.to_string(),
            params: ResourceUpdatedParams { uri: uri.into() },
        }
    }
}

/// Notification sent when the list of available resources has changed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceListChangedNotification {
    pub jsonrpc: String,
    pub method: String,
}

impl Default for ResourceListChangedNotification {
    fn default() -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            method: methods::NOTIFY_RESOURCE_LIST_CHANGED.to_string(),
        }
    }
}

/// Tool call result
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCallResult {
    pub content: Vec<ToolContent>,
    #[serde(rename = "isError", skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ToolContent {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "image")]
    Image { data: String, mime_type: String },
    #[serde(rename = "resource")]
    Resource { resource: ResourceContent },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceContent {
    pub uri: String,
    pub text: Option<String>,
    pub blob: Option<String>,
    #[serde(rename = "mimeType")]
    pub mime_type: Option<String>,
}

impl ToolCallResult {
    /// Create a text result
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content: vec![ToolContent::Text { text: text.into() }],
            is_error: None,
        }
    }

    /// Create a JSON result
    pub fn json(value: &impl Serialize) -> Self {
        let text = serde_json::to_string_pretty(value).unwrap_or_default();
        Self::text(text)
    }

    /// Create a result from tool output value, automatically tagging error responses.
    pub fn from_tool_output(value: &Value) -> Self {
        let is_err = value.get("error").is_some()
            || value.get("status").and_then(|v| v.as_str()) == Some("error");
        let text = serde_json::to_string_pretty(value).unwrap_or_default();
        Self {
            content: vec![ToolContent::Text { text }],
            is_error: if is_err { Some(true) } else { None },
        }
    }

    /// Create a result from tool output value with legacy error normalization.
    pub fn from_tool_output_normalized(value: &Value) -> Self {
        let normalized = crate::mcp::error_normalizer::normalize_tool_output(value.clone());
        Self::from_tool_output(&normalized)
    }

    /// Create an error result
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            content: vec![ToolContent::Text {
                text: message.into(),
            }],
            is_error: Some(true),
        }
    }
}

/// Resource definition (MCP 2025-11-25)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceDefinition {
    pub uri: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "mimeType", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

/// Resource URI template definition (MCP 2025-11-25)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceTemplate {
    #[serde(rename = "uriTemplate")]
    pub uri_template: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "mimeType", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

/// Prompt definition (MCP 2025-11-25)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptDefinition {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Vec<PromptArgument>>,
}

/// Prompt argument definition (MCP 2025-11-25)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptArgument {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
}

/// A message returned in a prompt response (MCP 2025-11-25)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptMessage {
    /// "user" or "assistant"
    pub role: String,
    pub content: PromptContent,
}

/// Text content within a prompt message (MCP 2025-11-25)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptContent {
    #[serde(rename = "type")]
    pub content_type: String,
    pub text: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct CountingStdioHandler {
        calls: Arc<AtomicUsize>,
    }

    impl McpHandler for CountingStdioHandler {
        fn handle_request(&self, request: McpRequest) -> McpResponse {
            self.calls.fetch_add(1, Ordering::SeqCst);
            McpResponse::success(request.id, serde_json::json!({"ok": true}))
        }

        fn handle_request_as(
            &self,
            request: McpRequest,
            _principal: Option<crate::auth::TransportPrincipal>,
        ) -> McpResponse {
            self.handle_request(request)
        }
    }

    #[test]
    fn stdio_rejects_tools_call_without_id() {
        let calls = Arc::new(AtomicUsize::new(0));
        let (_tx, rx) = std::sync::mpsc::channel();
        let server = McpServer::new(
            CountingStdioHandler {
                calls: Arc::clone(&calls),
            },
            rx,
        );
        let mut out = Vec::new();
        server
            .process_stdio_line(
                r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"memory_list","arguments":{}}}"#,
                &mut out,
            )
            .expect("process line");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "ADR #2: tools/call without id must be rejected before handler dispatch"
        );
        let resp: serde_json::Value =
            serde_json::from_slice(&out).expect("JSON-RPC error response must be emitted");
        assert_eq!(resp["error"]["code"], -32600, "{resp}");
    }
}
