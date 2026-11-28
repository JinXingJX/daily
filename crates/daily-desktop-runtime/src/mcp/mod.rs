//! Daily Local Streamable HTTP MCP Server + stdio bridge.
//!
//! Exposes Daily's workspace context, prompt library, worker routing, and mounted plugin
//! `contributes.tools` to external ACP agent harnesses over loopback HTTP (`127.0.0.1:0`) or
//! in-process MCP-over-ACP (`handle_jsonrpc_message`). Every plugin call still executes through
//! `capabilities.rs` and the SQLite task queue so `CapabilityRun` UI cards, approval gates,
//! proposals, and artifacts work identically for Native and ACP harnesses.

use crate::capabilities::{self, CapabilityDispatch, ObjectRef};
use crate::plugins::PluginToolEffect;
use crate::runtime::context::RuntimeContext;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_STDIO_LINE_BYTES: usize = 16 * 1024 * 1024;
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct McpTurnScope {
    pub(crate) session_id: u64,
    pub(crate) turn_id: u64,
    pub(crate) allowed_plugin_ids: Vec<String>,
    pub(crate) active_object: Option<ObjectRef>,
    pub(crate) workspace_root: PathBuf,
    pub(crate) require_approval_for_writes: bool,
    pub(crate) router: bool,
    pub(crate) worker: bool,
    pub(crate) closed: watch::Sender<bool>,
    pub(crate) deferred: watch::Sender<Option<DeferredCall>>,
    prompt_started: AtomicBool,
    requests: Mutex<HashMap<String, watch::Sender<bool>>>,
}

#[derive(Clone)]
pub(crate) struct DeferredCall {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) tool_id: String,
    pub(crate) input: Value,
    pub(crate) message: String,
}

impl McpTurnScope {
    pub(crate) fn new(
        session_id: u64,
        turn_id: u64,
        allowed_plugin_ids: Vec<String>,
        active_object: Option<ObjectRef>,
        workspace_root: PathBuf,
        require_approval_for_writes: bool,
        closed: watch::Sender<bool>,
    ) -> Self {
        Self {
            session_id,
            turn_id,
            allowed_plugin_ids,
            active_object,
            workspace_root,
            require_approval_for_writes,
            router: false,
            worker: false,
            closed,
            deferred: watch::channel(None).0,
            prompt_started: AtomicBool::new(false),
            requests: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn expected_object(&self) -> Option<&ObjectRef> {
        self.active_object.as_ref().filter(|_| self.worker)
    }

    pub(crate) fn start_prompt(&self) {
        self.prompt_started.store(true, Ordering::Release);
    }

    pub(crate) fn allows_plugin(&self, id: &str) -> bool {
        let id = crate::plugins::canonical_plugin_id(id);
        self.allowed_plugin_ids.contains(&id)
    }

    /// Revocation waits for an admission already committing to SQLite.
    pub(crate) fn admit<T>(&self, operation: impl FnOnce() -> T) -> Option<T> {
        let open = self.closed.borrow();
        let result = (!*open).then(operation);
        drop(open);
        result
    }

    fn begin_request(&self, id: &Value) -> Option<McpRequest<'_>> {
        let key = id.to_string();
        let mut requests = self.requests.lock().ok()?;
        if requests.contains_key(&key) {
            return None;
        }
        let (sender, cancelled) = watch::channel(false);
        requests.insert(key.clone(), sender);
        Some(McpRequest {
            scope: self,
            key,
            cancelled,
        })
    }

    fn cancel_request(&self, id: &Value) {
        if let Ok(requests) = self.requests.lock() {
            if let Some(cancel) = requests.get(&id.to_string()) {
                cancel.send_replace(true);
            }
        }
    }
}

struct McpRequest<'a> {
    scope: &'a McpTurnScope,
    key: String,
    cancelled: watch::Receiver<bool>,
}

impl Drop for McpRequest<'_> {
    fn drop(&mut self) {
        if let Ok(mut requests) = self.scope.requests.lock() {
            requests.remove(&self.key);
        }
    }
}

type McpTurns = Arc<Mutex<HashMap<String, Arc<McpTurnScope>>>>;

pub(crate) struct McpRegistration {
    turns: McpTurns,
    pub(crate) scope: Arc<McpTurnScope>,
    pub(crate) token: String,
}

impl Drop for McpRegistration {
    fn drop(&mut self) {
        self.scope.closed.send_replace(true);
        if let Ok(mut turns) = self.turns.lock() {
            turns.remove(&self.token);
        }
    }
}

struct RunningMcpServer {
    url: String,
    shutdown: watch::Sender<bool>,
}

#[derive(Default)]
pub(crate) struct McpServer {
    running: tokio::sync::Mutex<Option<RunningMcpServer>>,
    turns: McpTurns,
}

impl McpServer {
    pub(crate) async fn ensure_started(&self, app: &RuntimeContext) -> Result<String, String> {
        let mut guard = self.running.lock().await;
        if let Some(running) = guard.as_ref() {
            return Ok(running.url.clone());
        }

        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|error| format!("Failed to bind local Daily MCP server: {error}"))?;
        let port = listener
            .local_addr()
            .map_err(|error| format!("Failed to read MCP server address: {error}"))?
            .port();
        let url = format!("http://127.0.0.1:{port}/mcp");
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let turns = self.turns.clone();
        let app = app.clone();

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        let Ok((stream, _peer)) = accepted else {
                            break;
                        };
                        let app = app.clone();
                        let turns = turns.clone();
                        tokio::spawn(async move {
                            handle_connection(stream, port, app, turns).await;
                        });
                    }
                }
            }
        });

        *guard = Some(RunningMcpServer {
            url: url.clone(),
            shutdown: shutdown_tx,
        });
        Ok(url)
    }

    pub(crate) fn register_turn(&self, scope: McpTurnScope) -> Result<McpRegistration, String> {
        let token = generate_session_token()?;
        let scope = Arc::new(scope);
        self.turns
            .lock()
            .map_err(|_| "MCP turn table is unavailable.")?
            .insert(token.clone(), scope.clone());
        Ok(McpRegistration {
            turns: self.turns.clone(),
            scope,
            token,
        })
    }

    pub(crate) fn admit_turn<T>(
        &self,
        session_id: u64,
        turn_id: u64,
        operation: impl FnOnce() -> T,
    ) -> Option<T> {
        let scope = self
            .turns
            .lock()
            .ok()?
            .values()
            .find(|scope| scope.session_id == session_id && scope.turn_id == turn_id)?
            .clone();
        scope.admit(operation)
    }

    pub(crate) fn shutdown(&self) {
        if let Ok(mut turns) = self.turns.lock() {
            for (_, scope) in turns.drain() {
                scope.closed.send_replace(true);
            }
        }
        if let Ok(mut guard) = self.running.try_lock() {
            if let Some(running) = guard.take() {
                let _ = running.shutdown.send(true);
            }
        }
    }
}

fn generate_session_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|error| format!("Failed to generate a Daily MCP token: {error}"))?;
    let mut hex = String::with_capacity(64);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

fn valid_loopback_host(host: &str, port: u16) -> bool {
    let normalized = host.trim().to_ascii_lowercase();
    normalized == format!("127.0.0.1:{port}")
        || normalized == format!("localhost:{port}")
        || normalized == format!("[::1]:{port}")
}

fn valid_loopback_origin(origin: &str) -> bool {
    let normalized = origin.trim().to_ascii_lowercase();
    normalized.starts_with("http://127.0.0.1:")
        || normalized == "http://127.0.0.1"
        || normalized.starts_with("http://localhost:")
        || normalized == "http://localhost"
        || normalized.starts_with("http://[::1]:")
        || normalized == "http://[::1]"
}

async fn handle_connection(stream: TcpStream, port: u16, app: RuntimeContext, turns: McpTurns) {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    loop {
        let request =
            match tokio::time::timeout(HEADER_READ_TIMEOUT, read_http_request(&mut reader)).await {
                Ok(Ok(Some(req))) => req,
                Ok(Ok(None)) => break,
                Ok(Err(HttpParseError::PayloadTooLarge)) => {
                    let _ = write_http_response(
                        &mut write_half,
                        413,
                        "Payload Too Large",
                        "application/json",
                        b"{\"error\":\"Payload too large\"}",
                        true,
                    )
                    .await;
                    break;
                }
                Ok(Err(HttpParseError::BadRequest(msg))) => {
                    let body = json!({ "error": msg }).to_string();
                    let _ = write_http_response(
                        &mut write_half,
                        400,
                        "Bad Request",
                        "application/json",
                        body.as_bytes(),
                        true,
                    )
                    .await;
                    break;
                }
                Err(_) | Ok(Err(HttpParseError::Io)) => break,
            };

        let close_after = request
            .headers
            .get("connection")
            .is_some_and(|v| v.eq_ignore_ascii_case("close"));

        // 1. DNS rebinding protection: verify Host & optional Origin.
        let host_ok = request
            .headers
            .get("host")
            .is_some_and(|host| valid_loopback_host(host, port));
        let origin_ok = request
            .headers
            .get("origin")
            .is_none_or(|origin| valid_loopback_origin(origin));
        if !host_ok || !origin_ok {
            let _ = write_http_response(
                &mut write_half,
                403,
                "Forbidden",
                "application/json",
                b"{\"error\":\"Forbidden host or origin\"}",
                true,
            )
            .await;
            break;
        }

        // 2. Authenticate Bearer token against registered sessions.
        let scope = request
            .headers
            .get("authorization")
            .and_then(|value| {
                value
                    .strip_prefix("Bearer ")
                    .or_else(|| value.strip_prefix("bearer "))
            })
            .map(str::trim)
            .and_then(|presented| {
                let guard = turns.lock().ok()?;
                guard.iter().find_map(|(token, scope)| {
                    (constant_time_eq(token.as_bytes(), presented.as_bytes())
                        && !*scope.closed.borrow())
                    .then(|| scope.clone())
                })
            });
        let Some(scope) = scope else {
            let _ = write_http_response(
                &mut write_half,
                401,
                "Unauthorized",
                "application/json",
                b"{\"error\":\"Unauthorized\"}",
                close_after,
            )
            .await;
            if close_after {
                break;
            }
            continue;
        };

        // 3. Route path and method.
        let path = request.path.split('?').next().unwrap_or(&request.path);
        if path != "/mcp" {
            let _ = write_http_response(
                &mut write_half,
                404,
                "Not Found",
                "application/json",
                b"{\"error\":\"Not found\"}",
                close_after,
            )
            .await;
            if close_after {
                break;
            }
            continue;
        }

        match request.method.as_str() {
            "DELETE" => {
                let _ =
                    write_http_response(&mut write_half, 204, "No Content", "", b"", close_after)
                        .await;
            }
            "POST" => {
                let message: Value = match serde_json::from_slice(&request.body) {
                    Ok(val) => val,
                    Err(error) => {
                        let body = json!({
                            "jsonrpc": "2.0",
                            "id": Value::Null,
                            "error": { "code": -32700, "message": format!("Parse error: {error}") }
                        })
                        .to_string();
                        let _ = write_http_response(
                            &mut write_half,
                            400,
                            "Bad Request",
                            "application/json",
                            body.as_bytes(),
                            close_after,
                        )
                        .await;
                        if close_after {
                            break;
                        }
                        continue;
                    }
                };
                match handle_jsonrpc_message(&app, &scope, message).await {
                    Some(reply) => {
                        let body = reply.to_string();
                        let _ = write_http_response(
                            &mut write_half,
                            200,
                            "OK",
                            "application/json",
                            body.as_bytes(),
                            close_after,
                        )
                        .await;
                    }
                    None => {
                        let _ = write_http_response(
                            &mut write_half,
                            202,
                            "Accepted",
                            "",
                            b"",
                            close_after,
                        )
                        .await;
                    }
                }
            }
            _ => {
                let _ = write_http_response(
                    &mut write_half,
                    405,
                    "Method Not Allowed",
                    "application/json",
                    b"{\"error\":\"Method not allowed\"}",
                    close_after,
                )
                .await;
            }
        }

        if close_after {
            break;
        }
    }
}

struct HttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

enum HttpParseError {
    BadRequest(String),
    PayloadTooLarge,
    Io,
}

async fn read_http_request<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
) -> Result<Option<HttpRequest>, HttpParseError> {
    let mut header_bytes = Vec::new();
    let mut line = String::new();

    // Read request line
    let n = reader
        .read_line(&mut line)
        .await
        .map_err(|_| HttpParseError::Io)?;
    if n == 0 {
        return Ok(None);
    }
    header_bytes.extend_from_slice(line.as_bytes());
    if header_bytes.len() > MAX_HEADER_BYTES {
        return Err(HttpParseError::BadRequest("Headers too large".into()));
    }
    let request_line = line.trim_end_matches(['\r', '\n']);
    let mut parts = request_line.split_whitespace();
    let Some(method) = parts.next() else {
        return Err(HttpParseError::BadRequest("Missing HTTP method".into()));
    };
    let Some(path) = parts.next() else {
        return Err(HttpParseError::BadRequest("Missing HTTP path".into()));
    };
    let method = method.to_string();
    let path = path.to_string();

    // Read headers
    let mut headers = HashMap::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|_| HttpParseError::Io)?;
        if n == 0 {
            return Err(HttpParseError::BadRequest(
                "Unexpected EOF in headers".into(),
            ));
        }
        header_bytes.extend_from_slice(line.as_bytes());
        if header_bytes.len() > MAX_HEADER_BYTES {
            return Err(HttpParseError::BadRequest("Headers too large".into()));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }

    // Read body
    let body = if headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        read_chunked_body(reader).await?
    } else if let Some(len_str) = headers.get("content-length") {
        let len: usize = len_str
            .parse()
            .map_err(|_| HttpParseError::BadRequest("Invalid Content-Length".into()))?;
        if len > MAX_BODY_BYTES {
            return Err(HttpParseError::PayloadTooLarge);
        }
        let mut buf = vec![0u8; len];
        reader
            .read_exact(&mut buf)
            .await
            .map_err(|_| HttpParseError::Io)?;
        buf
    } else {
        Vec::new()
    };

    Ok(Some(HttpRequest {
        method,
        path,
        headers,
        body,
    }))
}

async fn read_chunked_body<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
) -> Result<Vec<u8>, HttpParseError> {
    let mut out = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|_| HttpParseError::Io)?;
        if n == 0 {
            return Err(HttpParseError::BadRequest(
                "Unexpected EOF in chunked body".into(),
            ));
        }
        let size_hex = line
            .trim_end_matches(['\r', '\n'])
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let chunk_size = usize::from_str_radix(size_hex, 16)
            .map_err(|_| HttpParseError::BadRequest("Invalid chunk size".into()))?;
        if chunk_size == 0 {
            // Drain trailing headers up to empty line.
            loop {
                line.clear();
                let n = reader
                    .read_line(&mut line)
                    .await
                    .map_err(|_| HttpParseError::Io)?;
                if n == 0 || line.trim_end_matches(['\r', '\n']).is_empty() {
                    break;
                }
            }
            break;
        }
        if out.len().saturating_add(chunk_size) > MAX_BODY_BYTES {
            return Err(HttpParseError::PayloadTooLarge);
        }
        let start = out.len();
        out.resize(start + chunk_size, 0);
        reader
            .read_exact(&mut out[start..])
            .await
            .map_err(|_| HttpParseError::Io)?;
        // Read trailing CRLF after chunk payload
        let mut crlf = [0u8; 2];
        reader
            .read_exact(&mut crlf)
            .await
            .map_err(|_| HttpParseError::Io)?;
    }
    Ok(out)
}

async fn write_http_response<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &[u8],
    close: bool,
) -> std::io::Result<()> {
    let conn = if close { "close" } else { "keep-alive" };
    let mut header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: {conn}\r\n",
        body.len()
    );
    if !content_type.is_empty() {
        header.push_str(&format!("Content-Type: {content_type}\r\n"));
    }
    header.push_str("\r\n");
    writer.write_all(header.as_bytes()).await?;
    if !body.is_empty() {
        writer.write_all(body).await?;
    }
    writer.flush().await
}

/// Core JSON-RPC 2.0 MCP message handler shared by the Streamable HTTP server and
/// MCP-over-ACP (`mcp/message`) bridge.
pub(crate) async fn handle_jsonrpc_message(
    app: &RuntimeContext,
    scope: &McpTurnScope,
    message: Value,
) -> Option<Value> {
    let id = message.get("id").cloned();
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        return id.map(|id| jsonrpc_error(id, -32600, "Invalid JSON-RPC request: missing method."));
    };
    let params = message.get("params").cloned().unwrap_or_else(|| json!({}));

    match method {
        "notifications/initialized" => None,
        "notifications/cancelled" => {
            if id.is_none() {
                scope.cancel_request(&params["requestId"]);
            }
            None
        }
        "ping" => id.map(|id| jsonrpc_ok(id, json!({}))),
        "initialize" => {
            let protocol_version = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .filter(|v| !v.trim().is_empty())
                .unwrap_or("2025-03-26");
            id.map(|id| {
                jsonrpc_ok(
                    id,
                    json!({
                        "protocolVersion": protocol_version,
                        "capabilities": {
                            "tools": { "listChanged": false }
                        },
                        "serverInfo": {
                            "name": "daily",
                            "version": env!("CARGO_PKG_VERSION")
                        }
                    }),
                )
            })
        }
        "tools/list" => id.map(|id| match scope.admit(|| build_tool_list(app, scope)) {
            Some(tools) => jsonrpc_ok(id, json!({ "tools": tools })),
            None => jsonrpc_error(id, -32000, "This MCP turn has ended."),
        }),
        "tools/call" => {
            let id = id.filter(|id| id.is_string() || id.is_number())?;
            let Some(request) = scope.begin_request(&id) else {
                return Some(jsonrpc_error(
                    id,
                    -32600,
                    "MCP request ID is already in use.",
                ));
            };
            let result = execute_tool_call(app, scope, &params, request.cancelled.clone()).await;
            Some(match result {
                Ok(tool_result) => jsonrpc_ok(id, tool_result),
                Err((code, msg)) => jsonrpc_error(id, code, &msg),
            })
        }
        other => id.map(|id| jsonrpc_error(id, -32601, &format!("Method not found: {other}"))),
    }
}

pub(crate) fn build_tool_list(app: &RuntimeContext, scope: &McpTurnScope) -> Vec<Value> {
    let mut tools = vec![
        json!({
            "name": "daily__get_context",
            "title": "Get Daily Workspace Context",
            "description": "Returns the active Daily session, workspace directory, focused plugin object, enabled plugins, and generated skills location.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
            "annotations": { "title": "Get Daily Workspace Context", "readOnlyHint": true, "destructiveHint": false }
        }),
        json!({
            "name": "daily__get_task_status",
            "title": "Get Daily Task Status",
            "description": "Inspects the current status, progress, artifact, or result of a queued Daily plugin workflow or worker task.",
            "inputSchema": {
                "type": "object",
                "properties": { "taskId": { "type": "string", "description": "Task identifier returned by a workflow or worker call." } },
                "required": ["taskId"],
                "additionalProperties": false
            },
            "annotations": { "title": "Get Daily Task Status", "readOnlyHint": true, "destructiveHint": false }
        }),
        json!({
            "name": "daily__search_prompts",
            "title": "Search Daily Prompt Templates",
            "description": "Search Daily plugin and personal domain prompt templates by keyword.",
            "inputSchema": {
                "type": "object",
                "properties": { "query": { "type": "string", "description": "Optional search keyword." } },
                "additionalProperties": false
            },
            "annotations": { "title": "Search Daily Prompt Templates", "readOnlyHint": true, "destructiveHint": false }
        }),
        json!({
            "name": "daily__get_prompt",
            "title": "Get Daily Prompt Template",
            "description": "Read the full instructions of a specific Daily prompt template by ID.",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string", "description": "Prompt template ID from daily__search_prompts." } },
                "required": ["id"],
                "additionalProperties": false
            },
            "annotations": { "title": "Get Daily Prompt Template", "readOnlyHint": true, "destructiveHint": false }
        }),
        json!({
            "name": "daily__list_workers",
            "title": "List Daily Workers",
            "description": "Lists configured Daily sub-agents and legacy plugin workers that can be invoked in the background.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
            "annotations": { "title": "List Daily Workers", "readOnlyHint": true, "destructiveHint": false }
        }),
        json!({
            "name": "daily__invoke_worker",
            "title": "Invoke Daily Worker",
            "description": "Queues a background Daily worker task using owner, role, optional scope, and message.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "owner": { "type": "string" },
                    "role": { "type": "string" },
                    "scope": { "type": "string" },
                    "message": { "type": "string" }
                },
                "required": ["owner", "role", "message"],
                "additionalProperties": false
            },
            "annotations": { "title": "Invoke Daily Worker", "readOnlyHint": false, "destructiveHint": false }
        }),
    ];

    if scope.router || scope.worker {
        tools.retain(|tool| {
            !matches!(
                tool["name"].as_str(),
                Some(
                    "daily__list_workers"
                        | "daily__invoke_worker"
                        | "daily__search_prompts"
                        | "daily__get_prompt"
                )
            )
        });
    } else if scope.require_approval_for_writes {
        tools.retain(|tool| tool["name"] != "daily__invoke_worker");
    }
    if scope.router {
        tools.extend(crate::workers::tool_definitions().into_iter().map(|(id, description, schema)| {
            json!({"name":format!("daily__{id}"),"description":description,"inputSchema":schema})
        }));
    }
    if scope.worker {
        tools.push(json!({"name":"daily__ask_user","description":"Pause the Worker until the user answers one question.",
            "inputSchema":crate::workers::question_schema()}));
    }
    if !scope.allowed_plugin_ids.is_empty() {
        tools.extend([
            json!({"name":"daily__list_skills","description":"List skill IDs, names and descriptions bound to this agent.",
                "inputSchema":{"type":"object","properties":{},"additionalProperties":false}}),
            json!({"name":"daily__get_skill","description":"Read a skill by its exact catalog ID.",
                "inputSchema":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false}}),
        ]);
    }
    for spec in capabilities::list_plugin_tools(
        &app.store,
        &scope.allowed_plugin_ids,
        scope.expected_object(),
    ) {
        let effect_label = match spec.tool.effect {
            PluginToolEffect::Read => "read",
            PluginToolEffect::Write => "write",
            PluginToolEffect::Proposal => "proposal",
            PluginToolEffect::Workflow => "workflow",
        };
        tools.push(json!({
            "name": spec.mcp_name,
            "title": spec.tool.title,
            "description": format!("[{}] {} (effect: {})", spec.plugin_name, spec.tool.description, effect_label),
            "inputSchema": spec.tool.input_schema,
            "annotations": {
                "title": spec.tool.title,
                "readOnlyHint": spec.tool.effect == PluginToolEffect::Read,
                "destructiveHint": spec.tool.effect == PluginToolEffect::Write
            }
        }));
    }

    tools
}

async fn execute_tool_call(
    app: &RuntimeContext,
    scope: &McpTurnScope,
    params: &Value,
    cancelled: watch::Receiver<bool>,
) -> Result<Value, (i64, String)> {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return Err((-32602, "tools/call requires a tool name.".into()));
    };
    let arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    if *cancelled.borrow() {
        return Ok(mcp_tool_err("Tool call cancelled."));
    }
    if !scope.prompt_started.load(Ordering::Acquire)
        || *scope.closed.borrow()
        || !capabilities::is_turn_running(&app.store, scope.session_id, scope.turn_id)
    {
        return Ok(mcp_tool_err("This MCP turn has ended."));
    }
    if (scope.router || scope.worker)
        && !build_tool_list(app, scope)
            .iter()
            .any(|tool| tool["name"] == name)
    {
        return Ok(mcp_tool_err("Tool is unavailable to this agent."));
    }
    if scope.router {
        if let Some(id) = name.strip_prefix("daily__").filter(|id| {
            crate::workers::tool_definitions()
                .iter()
                .any(|(known, _, _)| known == id)
        }) {
            return Ok(
                match scope.admit(|| {
                    crate::workers::call_tool(app, scope.session_id, scope.turn_id, id, arguments)
                }) {
                    Some(Ok(value)) => mcp_tool_ok(&value),
                    Some(Err(error)) => mcp_tool_err(&error),
                    None => mcp_tool_err("This MCP turn has ended."),
                },
            );
        }
    }
    match name {
        "daily__ask_user" if scope.worker => {
            match scope.admit(|| {
                crate::workers::ask_user(
                    &app.store,
                    scope.session_id,
                    scope.turn_id,
                    &arguments,
                    None,
                )
            }) {
                Some(Ok((id, question))) => {
                    scope.deferred.send_if_modified(|slot| {
                        if slot.is_some() {
                            return false;
                        }
                        *slot = Some(DeferredCall {
                            id: id.clone(),
                            title: "Ask the user".into(),
                            tool_id: name.into(),
                            input: arguments,
                            message: question,
                        });
                        true
                    });
                    Ok(mcp_tool_ok(
                        &json!({"status":"waiting_input","questionId":id}),
                    ))
                }
                Some(Err(error)) => Ok(mcp_tool_err(&error)),
                None => Ok(mcp_tool_err("This MCP turn has ended.")),
            }
        }
        "daily__list_skills" | "daily__get_skill" => {
            let result = if name == "daily__list_skills" {
                crate::skills::catalog(&app.store, &scope.allowed_plugin_ids)
            } else {
                crate::skills::get(
                    &app.store,
                    &scope.allowed_plugin_ids,
                    arguments["id"].as_str().unwrap_or_default(),
                )
            };
            Ok(match result {
                Ok(value) => mcp_tool_ok(&value),
                Err(error) => mcp_tool_err(&error),
            })
        }
        "daily__get_context" => {
            let active_object = scope
                .active_object
                .as_ref()
                .filter(|object| scope.router || scope.allows_plugin(&object.plugin_id));
            let enabled_plugins = app
                .store
                .state
                .lock()
                .ok()
                .map(|state| {
                    state
                        .plugins
                        .installed_manifests()
                        .into_iter()
                        .filter(|p| p.enabled && scope.allows_plugin(&p.identifier))
                        .map(|p| {
                            json!({
                                "id": p.identifier,
                                "name": p.name,
                                "tools": p.contributes.tools().iter().map(|t| capabilities::mcp_tool_name(&p.identifier, &t.id)).collect::<Vec<_>>()
                            })
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let value = json!({
                "sessionId": scope.session_id,
                "turnId": scope.turn_id,
                "workspaceRoot": scope.workspace_root,
                "activeObject": active_object,
                "enabledPlugins": enabled_plugins,
            });
            Ok(mcp_tool_ok(&value))
        }
        "daily__get_task_status" => {
            let task_id = arguments
                .get("taskId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            match capabilities::get_task_status(
                &app.store,
                scope.session_id,
                &scope.allowed_plugin_ids,
                task_id,
            ) {
                Ok(value) => Ok(mcp_tool_ok(&value)),
                Err(error) => Ok(mcp_tool_err(&error)),
            }
        }
        "daily__search_prompts" => match crate::prompts::list(&app.store, arguments) {
            Ok(mut value) => {
                if let Some(prompts) = value.as_array_mut() {
                    prompts.retain(|prompt| {
                        prompt["pluginId"]
                            .as_str()
                            .is_none_or(|id| scope.allows_plugin(id))
                    });
                }
                Ok(mcp_tool_ok(&value))
            }
            Err(error) => Ok(mcp_tool_err(&error)),
        },
        "daily__get_prompt" => {
            if arguments["id"]
                .as_str()
                .and_then(|id| id.split_once('/'))
                .is_some_and(|(owner, _)| !scope.allows_plugin(owner))
            {
                return Ok(mcp_tool_err("Prompt template is unavailable."));
            }
            match crate::prompts::get(&app.store, arguments) {
                Ok(value) => Ok(mcp_tool_ok(&value)),
                Err(error) => Ok(mcp_tool_err(&error)),
            }
        }
        "daily__list_workers" => match crate::workers::directory(&app.store) {
            Ok(mut value) => {
                if let Some(workers) = value.as_object_mut() {
                    workers.retain(|owner, _| scope.allows_plugin(owner));
                }
                Ok(mcp_tool_ok(&value))
            }
            Err(error) => Ok(mcp_tool_err(&error)),
        },
        "daily__invoke_worker" => {
            if scope.require_approval_for_writes {
                return Ok(mcp_tool_err(
                    "This permission mode does not allow MCP worker delegation.",
                ));
            }
            let Some(owner) = arguments["owner"]
                .as_str()
                .filter(|id| scope.allows_plugin(id))
            else {
                return Ok(mcp_tool_err("Worker is unavailable."));
            };
            let payload = json!({
                "owner": crate::plugins::canonical_plugin_id(owner),
                "role": arguments["role"],
                "scope": arguments["scope"],
                "message": arguments["message"],
                "originTurn": scope.turn_id,
            });
            match scope.admit(|| crate::workers::send(&app.store, Some(scope.session_id), payload))
            {
                Some(Ok(value)) => Ok(mcp_tool_ok(&value)),
                Some(Err(error)) => Ok(mcp_tool_err(&error)),
                None => Ok(mcp_tool_err("This MCP turn has ended.")),
            }
        }
        _ => {
            let specs = capabilities::list_plugin_tools(
                &app.store,
                &scope.allowed_plugin_ids,
                scope.expected_object(),
            );
            let Some(spec) = specs
                .into_iter()
                .find(|candidate| candidate.mcp_name == name)
            else {
                return Err((-32602, format!("Unknown MCP tool '{name}'.")));
            };

            let dispatch =
                match scope.admit(|| capabilities::invoke_for_mcp(app, &spec, arguments, scope)) {
                    Some(Ok(dispatch)) => dispatch,
                    Some(Err(error)) => return Ok(mcp_tool_err(&error)),
                    None => return Ok(mcp_tool_err("This MCP turn has ended.")),
                };

            match dispatch {
                CapabilityDispatch::WorkflowQueued { task_id, .. } => Ok(mcp_tool_ok(&json!({
                    "status": "queued",
                    "taskId": task_id,
                }))),
                CapabilityDispatch::AwaitCall { call_id } => {
                    match capabilities::await_mcp_call_result(
                        app,
                        scope.session_id,
                        &call_id,
                        scope,
                        cancelled,
                    )
                    .await
                    {
                        Ok(value) => Ok(mcp_tool_ok(&value)),
                        Err(error) => Ok(mcp_tool_err(&error)),
                    }
                }
            }
        }
    }
}

fn mcp_tool_ok(value: &Value) -> Value {
    let text = match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false
    })
}

fn mcp_tool_err(message: &str) -> Value {
    json!({
        "content": [{ "type": "text", "text": message }],
        "isError": true
    })
}

fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn jsonrpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
}

/// Runs a minimal newline-delimited JSON-RPC stdio <-> Streamable HTTP MCP bridge.
/// Used as a fallback when an external ACP server only supports `stdio` MCP servers.
pub async fn run_mcp_stdio_bridge(url: &str, token: &str) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .map_err(|error| format!("Failed to initialize MCP bridge HTTP client: {error}"))?;

    let mut reader = BufReader::new(tokio::io::stdin());
    let mut stdout = tokio::io::stdout();
    let mut line = Vec::new();

    loop {
        line.clear();
        let read = read_bounded_line(&mut reader, &mut line, MAX_STDIO_LINE_BYTES)
            .await
            .map_err(|error| format!("MCP stdio read failed: {error}"))?;
        if read == 0 {
            break;
        }
        let trimmed = std::str::from_utf8(&line)
            .map_err(|error| format!("MCP stdio UTF-8 error: {error}"))?
            .trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed_id = serde_json::from_str::<Value>(trimmed)
            .ok()
            .and_then(|v| v.get("id").cloned());

        let response = client
            .post(url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .body(trimmed.to_string())
            .send()
            .await;

        match response {
            Ok(resp) => {
                let status = resp.status();
                let bytes = resp.bytes().await.unwrap_or_default();
                if status.as_u16() == 202 || bytes.is_empty() {
                    continue;
                }
                if !status.is_success() {
                    if let Some(id) = parsed_id {
                        let err_frame = jsonrpc_error(
                            id,
                            -32000,
                            &format!(
                                "Daily MCP server returned HTTP {}: {}",
                                status.as_u16(),
                                String::from_utf8_lossy(&bytes)
                            ),
                        );
                        write_stdio_json(&mut stdout, &err_frame).await?;
                    }
                    continue;
                }
                if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
                    write_stdio_json(&mut stdout, &value).await?;
                }
            }
            Err(error) => {
                if let Some(id) = parsed_id {
                    let err_frame = jsonrpc_error(
                        id,
                        -32000,
                        &format!("Daily MCP bridge HTTP request failed: {error}"),
                    );
                    write_stdio_json(&mut stdout, &err_frame).await?;
                }
            }
        }
    }

    Ok(())
}

async fn write_stdio_json<W: tokio::io::AsyncWrite + Unpin>(
    stdout: &mut W,
    value: &Value,
) -> Result<(), String> {
    let encoded =
        serde_json::to_vec(value).map_err(|error| format!("MCP stdio encode error: {error}"))?;
    stdout
        .write_all(&encoded)
        .await
        .map_err(|error| format!("MCP stdio write error: {error}"))?;
    stdout
        .write_all(b"\n")
        .await
        .map_err(|error| format!("MCP stdio write error: {error}"))?;
    stdout
        .flush()
        .await
        .map_err(|error| format!("MCP stdio flush error: {error}"))
}

async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    limit: usize,
) -> std::io::Result<usize> {
    let mut total = 0;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(total);
        }
        let newline = available.iter().position(|&b| b == b'\n');
        let take = newline.map_or(available.len(), |idx| idx + 1);
        if total.saturating_add(take) > limit {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "MCP stdio frame exceeds size limit",
            ));
        }
        buf.extend_from_slice(&available[..take]);
        reader.consume(take);
        total += take;
        if newline.is_some() {
            return Ok(total);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::InstallLocalDevPluginInput;
    use crate::runtime::DailyRuntime;

    fn install_test_plugin(runtime: &DailyRuntime) -> String {
        let plugin_dir = runtime.project_root().join("mcp-demo-plugin");
        let manifest_dir = plugin_dir.join(".daily-plugin");
        std::fs::create_dir_all(&manifest_dir).unwrap();
        let manifest_path = manifest_dir.join("plugin.json");
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&json!({
                "identifier": "demo.notes",
                "name": "Demo Notes",
                "version": "1.0.0",
                "description": "Notes test plugin",
                "entry": "index.js",
                "contributes": {
                    "tools": [
                        {
                            "id": "list_notes",
                            "title": "List notes",
                            "description": "Return all saved notes",
                            "effect": "read",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "tag": { "type": "string" }
                                }
                            }
                        },
                        {
                            "id": "save_note",
                            "title": "Save note",
                            "description": "Save a note",
                            "effect": "write",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "text": { "type": "string" }
                                },
                                "required": ["text"]
                            }
                        },
                        {
                            "id": "update_note",
                            "title": "Update note",
                            "description": "Save changes to the assigned note",
                            "effect": "write",
                            "targetKind": "note",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "target": {
                                        "type": "object",
                                        "properties": {
                                            "pluginId": {"type": "string"},
                                            "kind": {"type": "string"},
                                            "id": {"type": "string"}
                                        },
                                        "required": ["pluginId", "kind", "id"]
                                    },
                                    "text": {"type": "string"}
                                },
                                "required": ["target", "text"]
                            }
                        }
                    ]
                }
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(manifest_dir.join("index.js"), "export default {};").unwrap();
        runtime
            .store()
            .state
            .lock()
            .unwrap()
            .install_local_dev_plugin(InstallLocalDevPluginInput {
                manifest_path: manifest_path.display().to_string(),
                dev_url: None,
            })
            .unwrap();
        capabilities::ready(
            runtime.store(),
            "demo.notes",
            json!({"token": "tok-1", "tools": ["list_notes", "save_note", "update_note"]}),
        )
        .unwrap();
        "demo.notes".into()
    }

    #[tokio::test]
    async fn native_and_acp_worker_tools_share_schema_object_scope_and_approval() {
        use daily_agent_core::{AgentToolCall, AgentToolExecution, ToolInvocation};

        let runtime = DailyRuntime::test_runtime();
        let plugin_id = install_test_plugin(&runtime);
        let turn_id = runtime
            .store()
            .state
            .lock()
            .unwrap()
            .queue_turn(1, "Update one note", vec![])
            .unwrap();
        let assigned = ObjectRef {
            plugin_id: plugin_id.clone(),
            kind: "note".into(),
            id: "note-1".into(),
        };
        let mut scope = McpTurnScope::new(
            1,
            turn_id,
            vec![plugin_id.clone()],
            Some(assigned.clone()),
            runtime.project_root().to_path_buf(),
            true,
            watch::channel(false).0,
        );
        scope.worker = true;
        scope.start_prompt();
        let native = capabilities::tools(
            &runtime.handle,
            1,
            turn_id,
            &scope.allowed_plugin_ids,
            true,
            Some(&assigned),
        )
        .into_iter()
        .find(|tool| tool.id == "plugin.demo.notes.update_note")
        .unwrap();
        let mcp = build_tool_list(&runtime.handle, &scope);
        let definition = mcp
            .iter()
            .find(|tool| tool["name"] == "daily__demo_notes__update_note")
            .unwrap();
        assert_eq!(definition["inputSchema"], native.input_schema);

        let spec = capabilities::list_plugin_tools(
            runtime.store(),
            &scope.allowed_plugin_ids,
            scope.expected_object(),
        )
        .into_iter()
        .find(|spec| spec.tool.id == "update_note")
        .unwrap();
        let native_call = |input: Value| AgentToolCall {
            tool_id: native.id.clone(),
            rationale: String::new(),
            input,
            invocation: Some(ToolInvocation {
                run_id: "native-run".into(),
                call_id: "native-call".into(),
                ply: 1,
                index: 0,
            }),
            delegated_scope: None,
        };
        let unassigned = ObjectRef {
            id: "note-2".into(),
            ..assigned.clone()
        };
        for input in [
            json!({"target": unassigned, "text": "Outside the scope"}),
            json!({"target": assigned}),
        ] {
            let native_error = native
                .execute(native_call(input.clone()))
                .await
                .err()
                .unwrap();
            let acp_error =
                capabilities::invoke_for_mcp(&runtime.handle, &spec, input, &scope).unwrap_err();
            assert_eq!(native_error, acp_error);
        }

        let input = json!({"target": assigned, "text": "Approved text"});
        assert!(matches!(
            native.execute(native_call(input.clone())).await.unwrap(),
            AgentToolExecution::Pending(_)
        ));
        assert!(matches!(
            capabilities::invoke_for_mcp(&runtime.handle, &spec, input, &scope).unwrap(),
            CapabilityDispatch::AwaitCall { .. }
        ));
        let runs = capabilities::runs(runtime.store(), json!({"sessionId":1})).unwrap();
        let runs = runs["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 2);
        assert!(runs
            .iter()
            .all(|run| run["status"] == "approval" && run["taskId"].is_null()));
        runtime.shutdown();
        let _ = std::fs::remove_dir_all(runtime.project_root());
    }

    #[tokio::test]
    async fn http_mcp_server_enforces_host_and_bearer_auth_and_runs_plugin_tool() {
        let runtime = DailyRuntime::test_runtime();
        let plugin_id = install_test_plugin(&runtime);
        let url = runtime
            .store()
            .mcp
            .ensure_started(&runtime.handle)
            .await
            .unwrap();
        let turn = runtime
            .store()
            .state
            .lock()
            .unwrap()
            .queue_turn(1, "Find notes", vec![])
            .unwrap();
        let scope = McpTurnScope::new(
            1,
            turn,
            vec![plugin_id.clone()],
            None,
            runtime.project_root().to_path_buf(),
            true,
            watch::channel(false).0,
        );
        scope.start_prompt();
        let registration = runtime.store().mcp.register_turn(scope).unwrap();
        let token = registration.token.clone();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // 1. Missing token -> 401
        let unauth = client
            .post(&url)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status().as_u16(), 401);

        // 2. DNS-rebinding spoofed Host -> 403
        let parsed_port: u16 = url
            .trim_start_matches("http://127.0.0.1:")
            .trim_end_matches("/mcp")
            .parse()
            .unwrap();
        let mut raw = TcpStream::connect(("127.0.0.1", parsed_port))
            .await
            .unwrap();
        raw.write_all(
            format!(
                "POST /mcp HTTP/1.1\r\nHost: evil.example:{parsed_port}\r\nAuthorization: Bearer {token}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        let mut resp_bytes = Vec::new();
        raw.read_to_end(&mut resp_bytes).await.unwrap();
        let resp_text = String::from_utf8_lossy(&resp_bytes);
        assert!(resp_text.starts_with("HTTP/1.1 403"));

        // 3. Valid initialize + tools/list
        let init: Value = client
            .post(&url)
            .header("Authorization", format!("Bearer {token}"))
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "daily");

        let list: Value = client
            .post(&url)
            .header("Authorization", format!("Bearer {token}"))
            .json(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let tool_names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(tool_names.contains(&"daily__get_context"));
        assert!(tool_names.contains(&"daily__demo_notes__list_notes"));

        // 4. Call plugin read tool and simulate plugin background worker claiming + finishing it
        let worker_store = runtime.handle.store.clone();
        let worker = tokio::spawn(async move {
            for _ in 0..40 {
                let claim = worker_store
                    .tasks
                    .rpc(
                        "demo.notes",
                        "tasks.claim",
                        json!({"kinds":["daily.capability"]}),
                    )
                    .unwrap();
                if !claim.is_null() {
                    worker_store
                        .tasks
                        .rpc(
                            "demo.notes",
                            "tasks.finish",
                            json!({
                                "taskId": claim["task"]["id"],
                                "leaseToken": claim["leaseToken"],
                                "status": "completed",
                                "result": {"notes": ["alpha", "beta"]}
                            }),
                        )
                        .unwrap();
                    return;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            panic!("Plugin task was never queued");
        });

        let call: Value = client
            .post(&url)
            .header("Authorization", format!("Bearer {token}"))
            .json(&json!({
                "jsonrpc":"2.0",
                "id":3,
                "method":"tools/call",
                "params":{"name":"daily__demo_notes__list_notes","arguments":{"tag":"work"}}
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        worker.await.unwrap();
        assert_eq!(call["result"]["isError"], false);
        assert!(call["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("alpha"));

        drop(registration);
        let expired = client
            .post(&url)
            .bearer_auth(&token)
            .json(&json!({"jsonrpc":"2.0","id":4,"method":"tools/list"}))
            .send()
            .await
            .unwrap();
        assert_eq!(expired.status().as_u16(), 401);
        runtime.store().mcp.shutdown();
        let _ = std::fs::remove_dir_all(runtime.project_root());
    }

    #[tokio::test]
    async fn confines_tools_approvals_and_task_results_to_their_scope() {
        let runtime = DailyRuntime::test_runtime();
        let plugin_id = install_test_plugin(&runtime);
        let turn = runtime
            .store()
            .state
            .lock()
            .unwrap()
            .queue_turn(1, "Keep these notes", vec![])
            .unwrap();
        let scope = |plugins| {
            let scope = McpTurnScope::new(
                1,
                turn,
                plugins,
                None,
                runtime.project_root().to_path_buf(),
                true,
                watch::channel(false).0,
            );
            scope.start_prompt();
            scope
        };
        let unmounted = scope(vec![]);
        let mounted = runtime
            .store()
            .mcp
            .register_turn(scope(vec![plugin_id.clone()]))
            .unwrap();
        let request = |id, text| {
            json!({
                "jsonrpc":"2.0","id":id,"method":"tools/call",
                "params":{"name":"daily__demo_notes__save_note","arguments":{"text":text}}
            })
        };
        let denied = handle_jsonrpc_message(&runtime.handle, &unmounted, request(1, "Unavailable"))
            .await
            .unwrap();
        assert_eq!(denied["error"]["code"], -32602);
        let list = build_tool_list(&runtime.handle, &unmounted);
        assert!(!list
            .iter()
            .any(|tool| tool["name"] == "daily__demo_notes__save_note"));

        let run_call = |id, text: &'static str| {
            let app = runtime.handle.clone();
            let scope = mounted.scope.clone();
            let message = request(id, text);
            tokio::spawn(
                async move { handle_jsonrpc_message(&app, &scope, message).await.unwrap() },
            )
        };
        let pending_id = || async {
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    let runs = capabilities::runs(runtime.store(), json!({"sessionId":1})).unwrap();
                    if let Some(id) = runs["runs"].as_array().unwrap().iter().find_map(|run| {
                        let id = run["id"].as_str()?;
                        (run["status"] == "approval").then(|| id.to_owned())
                    }) {
                        return id;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap()
        };

        let first = run_call(2, "First note");
        let first_id = pending_id().await;
        capabilities::decide(&runtime.handle, json!({"id":first_id,"allow":true})).unwrap();
        let claim = runtime
            .store()
            .tasks
            .rpc(
                &plugin_id,
                "tasks.claim",
                json!({"kinds":["daily.capability"]}),
            )
            .unwrap();
        let task_id = claim["task"]["id"].as_str().unwrap();
        let allowed = vec![plugin_id.clone()];
        assert!(capabilities::get_task_status(runtime.store(), 1, &allowed, task_id).is_ok());
        assert!(capabilities::get_task_status(runtime.store(), 2, &allowed, task_id).is_err());
        assert!(capabilities::get_task_status(runtime.store(), 1, &[], task_id).is_err());
        runtime.store().tasks.rpc(&plugin_id, "tasks.finish", json!({
            "taskId":task_id,"leaseToken":claim["leaseToken"],"status":"completed","result":{"saved":true}
        })).unwrap();
        assert_eq!(first.await.unwrap()["result"]["isError"], false);

        let second = run_call(3, "Different content");
        let second_id = pending_id().await;
        mounted.scope.closed.send_replace(true);
        assert!(
            capabilities::decide(&runtime.handle, json!({"id":second_id,"allow":true})).is_err()
        );
        assert_eq!(second.await.unwrap()["result"]["isError"], true);
        let late = handle_jsonrpc_message(&runtime.handle, &mounted.scope, request(4, "Too late"))
            .await
            .unwrap();
        assert_eq!(late["result"]["isError"], true);
        let no_new_task = runtime
            .store()
            .tasks
            .rpc(
                &plugin_id,
                "tasks.claim",
                json!({"kinds":["daily.capability"]}),
            )
            .unwrap();
        assert!(no_new_task.is_null());
    }
}
