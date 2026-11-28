//! Daily Local Streamable HTTP MCP Server + stdio bridge.
//!
//! Exposes Daily's workspace context, prompt library, worker routing, and mounted plugin
//! `contributes.tools` to external ACP agent harnesses over loopback HTTP (`127.0.0.1:0`) or
//! in-process MCP-over-ACP (`handle_jsonrpc_message`). Every plugin call still executes through
//! `capabilities.rs` and the SQLite task queue so `CapabilityRun` UI cards, approval gates,
//! proposals, and artifacts work identically for Native and ACP harnesses.

mod http;
mod stdio;
#[cfg(test)]
mod tests;
mod tools;

pub use stdio::run_mcp_stdio_bridge;
pub(crate) use tools::build_tool_list;

use crate::capabilities::ObjectRef;
use crate::runtime::context::RuntimeContext;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio::sync::watch;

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
    pub(super) prompt_started: AtomicBool,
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

pub(super) type McpTurns = Arc<Mutex<HashMap<String, Arc<McpTurnScope>>>>;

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
                            http::handle_connection(stream, port, app, turns).await;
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
        let token = crate::util::random_hex(32);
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

/// Core JSON-RPC 2.0 MCP message handler shared by the Streamable HTTP server and
/// MCP-over-ACP (`mcp/message`) bridge.
pub(crate) async fn handle_jsonrpc_message(
    app: &RuntimeContext,
    scope: &McpTurnScope,
    message: Value,
) -> Option<Value> {
    let id = message.get("id").cloned();
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        return id.map(|id| {
            tools::jsonrpc_error(id, -32600, "Invalid JSON-RPC request: missing method.")
        });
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
        "ping" => id.map(|id| tools::jsonrpc_ok(id, json!({}))),
        "initialize" => {
            let protocol_version = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .filter(|v| !v.trim().is_empty())
                .unwrap_or("2025-03-26");
            id.map(|id| {
                tools::jsonrpc_ok(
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
            Some(tools) => tools::jsonrpc_ok(id, json!({ "tools": tools })),
            None => tools::jsonrpc_error(id, -32000, "This MCP turn has ended."),
        }),
        "tools/call" => {
            let id = id.filter(|id| id.is_string() || id.is_number())?;
            let Some(request) = scope.begin_request(&id) else {
                return Some(tools::jsonrpc_error(
                    id,
                    -32600,
                    "MCP request ID is already in use.",
                ));
            };
            let result =
                tools::execute_tool_call(app, scope, &params, request.cancelled.clone()).await;
            Some(match result {
                Ok(tool_result) => tools::jsonrpc_ok(id, tool_result),
                Err((code, msg)) => tools::jsonrpc_error(id, code, &msg),
            })
        }
        other => {
            id.map(|id| tools::jsonrpc_error(id, -32601, &format!("Method not found: {other}")))
        }
    }
}
