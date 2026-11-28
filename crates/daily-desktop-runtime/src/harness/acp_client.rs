//! Pure-Rust JSON-RPC 2.0 ACP (Agent Client Protocol) stdio client.
//!
//! Spawns a local ACP CLI process (e.g. `agy acp`, `claude-agent-acp`, `codex-acp`, or any
//! custom ACP binary) with `kill_on_drop(true)`, negotiates protocol v2/v1, correlates
//! JSON-RPC requests/responses, skips non-JSON diagnostic stdout lines, and routes incoming
//! agent requests (`session/request_permission`, `mcp/*`) and notifications (`session/update`).

use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};

const MAX_ACP_LINE_BYTES: usize = 16 * 1024 * 1024;
const MAX_DIAGNOSTIC_LINES: usize = 50;

#[derive(Debug)]
pub(crate) struct AcpIncomingRequest {
    pub(crate) id: Value,
    pub(crate) method: String,
    pub(crate) params: Value,
}

#[derive(Debug)]
pub(crate) struct AcpNotification {
    pub(crate) method: String,
    pub(crate) params: Value,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SessionModelCatalog {
    pub(crate) models: Vec<String>,
    pub(crate) default_model: Option<String>,
    pub(crate) thought_levels: Vec<String>,
    pub(crate) default_thought_level: Option<String>,
    pub(crate) model_config_id: Option<String>,
    pub(crate) thought_config_id: Option<String>,
}

type PendingRequests = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

#[derive(Clone)]
pub(crate) struct AcpClient {
    stdin_tx: mpsc::UnboundedSender<Option<String>>,
    pending: PendingRequests,
    next_id: Arc<AtomicU64>,
    child: Arc<Mutex<Option<Child>>>,
    stdout_notes: Arc<Mutex<Vec<String>>>,
    stderr_tail: Arc<Mutex<Vec<String>>>,
}

impl AcpClient {
    pub(crate) fn spawn(
        program: &Path,
        args: &[String],
        cwd: &Path,
        env: &BTreeMap<String, String>,
    ) -> Result<
        (
            Self,
            mpsc::UnboundedReceiver<AcpIncomingRequest>,
            mpsc::UnboundedReceiver<AcpNotification>,
        ),
        String,
    > {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        // Ensure standard user/Homebrew bin directories are in PATH for shebang scripts.
        let mut path_entries: Vec<std::path::PathBuf> = std::env::var_os("PATH")
            .map(|paths| std::env::split_paths(&paths).collect())
            .unwrap_or_default();
        if let Some(home) = crate::util::home_dir() {
            for extra in [home.join(".local/bin"), home.join(".cargo/bin")] {
                if !path_entries.contains(&extra) {
                    path_entries.push(extra);
                }
            }
        }
        for extra in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
            let p = std::path::PathBuf::from(extra);
            if !path_entries.contains(&p) {
                path_entries.push(p);
            }
        }
        if let Ok(joined) = std::env::join_paths(path_entries) {
            cmd.env("PATH", joined);
        }

        for (key, value) in env {
            cmd.env(key, value);
        }

        let mut child = cmd.spawn().map_err(|error| {
            format!(
                "Failed to spawn ACP process '{}': {error}",
                program.display()
            )
        })?;

        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "ACP child stdin was unavailable.".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "ACP child stdout was unavailable.".to_string())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "ACP child stderr was unavailable.".to_string())?;

        let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel::<Option<String>>();
        let (incoming_tx, incoming_rx) = mpsc::unbounded_channel::<AcpIncomingRequest>();
        let (notif_tx, notif_rx) = mpsc::unbounded_channel::<AcpNotification>();
        let pending: PendingRequests = Arc::new(Mutex::new(HashMap::new()));
        let stdout_notes: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let stderr_tail: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

        // Writer task
        tokio::spawn(async move {
            while let Some(Some(line)) = stdin_rx.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
                if stdin.write_all(b"\n").await.is_err() {
                    break;
                }
                if stdin.flush().await.is_err() {
                    break;
                }
            }
        });

        // Stderr collector task
        let stderr_buf = stderr_tail.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            let mut line = Vec::new();
            loop {
                line.clear();
                match read_bounded_line(&mut reader, &mut line, 64 * 1024).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let text = String::from_utf8_lossy(&line).trim().to_string();
                        if !text.is_empty() {
                            push_bounded(&stderr_buf, text);
                        }
                    }
                }
            }
        });

        // Stdout JSON-RPC reader task
        let pending_reader = pending.clone();
        let notes_reader = stdout_notes.clone();
        let stderr_reader = stderr_tail.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            let mut line = Vec::new();
            loop {
                line.clear();
                match read_bounded_line(&mut reader, &mut line, MAX_ACP_LINE_BYTES).await {
                    Ok(0) => break,
                    Ok(_) => {
                        let raw = String::from_utf8_lossy(&line);
                        let trimmed = raw.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
                            // Non-JSON diagnostic stdout (e.g. Antigravity auth link prompt).
                            push_bounded(&notes_reader, trimmed.to_string());
                            continue;
                        };
                        let Some(obj) = value.as_object() else {
                            push_bounded(&notes_reader, trimmed.to_string());
                            continue;
                        };

                        if let Some(method) = obj.get("method").and_then(Value::as_str) {
                            let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));
                            if let Some(id) = obj.get("id").cloned() {
                                let _ = incoming_tx.send(AcpIncomingRequest {
                                    id,
                                    method: method.to_string(),
                                    params,
                                });
                            } else {
                                let _ = notif_tx.send(AcpNotification {
                                    method: method.to_string(),
                                    params,
                                });
                            }
                        } else if let Some(id_val) = obj.get("id") {
                            let id_num = id_val
                                .as_u64()
                                .or_else(|| id_val.as_str().and_then(|s| s.parse::<u64>().ok()));
                            if let Some(id_num) = id_num {
                                let tx = pending_reader
                                    .lock()
                                    .ok()
                                    .and_then(|mut map| map.remove(&id_num));
                                if let Some(tx) = tx {
                                    if let Some(error) = obj.get("error") {
                                        let message = error
                                            .get("message")
                                            .and_then(Value::as_str)
                                            .unwrap_or("ACP request failed");
                                        let detail = error
                                            .get("data")
                                            .and_then(|d| {
                                                d.as_str()
                                                    .map(str::to_string)
                                                    .or_else(|| Some(d.to_string()))
                                            })
                                            .filter(|d| !d.is_empty() && d != "null");
                                        let full = match detail {
                                            Some(d) => format!("{message}: {d}"),
                                            None => message.to_string(),
                                        };
                                        let _ = tx.send(Err(full));
                                    } else {
                                        let result =
                                            obj.get("result").cloned().unwrap_or(Value::Null);
                                        let _ = tx.send(Ok(result));
                                    }
                                }
                            }
                        }
                    }
                    Err(error) => {
                        push_bounded(&notes_reader, format!("ACP stdout read error: {error}"));
                        break;
                    }
                }
            }

            // Fail any in-flight pending requests when process exits / stdout closes.
            let diag = format_diagnostics(&notes_reader, &stderr_reader);
            let close_msg = if diag.is_empty() {
                "ACP process exited unexpectedly.".to_string()
            } else {
                format!("ACP process exited unexpectedly: {diag}")
            };
            if let Ok(mut map) = pending_reader.lock() {
                for (_, tx) in map.drain() {
                    let _ = tx.send(Err(close_msg.clone()));
                }
            }
        });

        Ok((
            Self {
                stdin_tx,
                pending,
                next_id: Arc::new(AtomicU64::new(1)),
                child: Arc::new(Mutex::new(Some(child))),
                stdout_notes,
                stderr_tail,
            },
            incoming_rx,
            notif_rx,
        ))
    }

    pub(crate) async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self
                .pending
                .lock()
                .map_err(|_| "ACP pending table unavailable.".to_string())?;
            guard.insert(id, tx);
        }

        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        })
        .to_string();

        if self.stdin_tx.send(Some(payload)).is_err() {
            if let Ok(mut guard) = self.pending.lock() {
                guard.remove(&id);
            }
            return Err("ACP process stdin is closed.".into());
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("ACP request was aborted because the process closed.".into()),
            Err(_) => {
                if let Ok(mut guard) = self.pending.lock() {
                    guard.remove(&id);
                }
                Err(format!("ACP request '{method}' timed out."))
            }
        }
    }

    pub(crate) fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        })
        .to_string();
        self.stdin_tx
            .send(Some(payload))
            .map_err(|_| "ACP process stdin is closed.".to_string())
    }

    pub(crate) fn send_response(&self, id: Value, result: Value) -> Result<(), String> {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result
        })
        .to_string();
        self.stdin_tx
            .send(Some(payload))
            .map_err(|_| "ACP process stdin is closed.".to_string())
    }

    pub(crate) fn send_error(&self, id: Value, code: i64, message: &str) -> Result<(), String> {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message }
        })
        .to_string();
        self.stdin_tx
            .send(Some(payload))
            .map_err(|_| "ACP process stdin is closed.".to_string())
    }

    pub(crate) fn diagnostics_summary(&self) -> String {
        format_diagnostics(&self.stdout_notes, &self.stderr_tail)
    }

    pub(crate) fn extract_auth_url(&self) -> Option<String> {
        let notes = self
            .stdout_notes
            .lock()
            .ok()
            .map(|v| v.clone())
            .unwrap_or_default();
        let errs = self
            .stderr_tail
            .lock()
            .ok()
            .map(|v| v.clone())
            .unwrap_or_default();
        for line in notes.into_iter().chain(errs) {
            if let Some(url) = extract_url_from_line(&line) {
                return Some(url);
            }
        }
        None
    }

    pub(crate) fn shutdown(&self) {
        if let Ok(mut guard) = self.child.lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.start_kill();
            }
        }
    }

    pub(crate) async fn finish(&self, timeout: Duration) {
        let _ = self.stdin_tx.send(None);
        let child = self.child.lock().ok().and_then(|mut guard| guard.take());
        if let Some(mut child) = child {
            // Closing stdin lets the Agent flush its session before kill-on-drop takes effect.
            let _ = tokio::time::timeout(timeout, child.wait()).await;
        }
    }
}

fn push_bounded(buf: &Arc<Mutex<Vec<String>>>, line: String) {
    if let Ok(mut guard) = buf.lock() {
        guard.push(line);
        if guard.len() > MAX_DIAGNOSTIC_LINES {
            let drain = guard.len() - MAX_DIAGNOSTIC_LINES;
            guard.drain(0..drain);
        }
    }
}

fn format_diagnostics(
    stdout_notes: &Arc<Mutex<Vec<String>>>,
    stderr_tail: &Arc<Mutex<Vec<String>>>,
) -> String {
    let mut parts = Vec::new();
    if let Ok(notes) = stdout_notes.lock() {
        if !notes.is_empty() {
            parts.push(
                notes
                    .iter()
                    .rev()
                    .take(6)
                    .rev()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" | "),
            );
        }
    }
    if let Ok(errs) = stderr_tail.lock() {
        if !errs.is_empty() {
            parts.push(
                errs.iter()
                    .rev()
                    .take(6)
                    .rev()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" | "),
            );
        }
    }
    parts.join(" | ")
}

fn extract_url_from_line(line: &str) -> Option<String> {
    for prefix in ["https://", "http://"] {
        if let Some(start) = line.find(prefix) {
            let rest = &line[start..];
            let end = rest
                .find(|ch: char| ch.is_whitespace() || matches!(ch, '"' | '\'' | ')' | '>' | ']'))
                .unwrap_or(rest.len());
            let candidate = rest[..end].trim_end_matches(['.', ',', ';']);
            if candidate.len() > prefix.len() {
                return Some(candidate.to_string());
            }
        }
    }
    None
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
                "ACP JSON-RPC line exceeds size limit",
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

/// Parses available models and thinking levels from an ACP `session/new`, `session/resume`,
/// or `config_option_update` payload (supports both ACP v2 `configOptions` and v1 `models`).
pub(crate) fn parse_session_models(payload: &Value) -> SessionModelCatalog {
    let mut catalog = SessionModelCatalog::default();

    if let Some(options) = payload.get("configOptions").and_then(Value::as_array) {
        for option in options {
            let id = option
                .get("configId")
                .or_else(|| option.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let category = option.get("category").and_then(Value::as_str).unwrap_or("");
            let current = option
                .get("currentValue")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let values = extract_config_option_values(option);

            if category == "model" || id == "model" {
                catalog.model_config_id = (!id.is_empty()).then(|| id.to_string());
                catalog.models = values;
                catalog.default_model = current.or_else(|| catalog.models.first().cloned());
            } else if category == "thought_level"
                || id == "thought_level"
                || id == "thinking_level"
                || id == "reasoning_effort"
            {
                catalog.thought_config_id = (!id.is_empty()).then(|| id.to_string());
                catalog.thought_levels = values;
                catalog.default_thought_level =
                    current.or_else(|| catalog.thought_levels.first().cloned());
            }
        }
    }

    // ACP v1 fallback: `models.availableModels` / `models.currentModelId`.
    if catalog.models.is_empty() {
        if let Some(models_obj) = payload.get("models") {
            if let Some(list) = models_obj.get("availableModels").and_then(Value::as_array) {
                for item in list {
                    let candidate = item
                        .get("modelId")
                        .or_else(|| item.get("id"))
                        .or_else(|| item.get("value"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if let Some(model_id) = candidate {
                        if !catalog.models.iter().any(|m| m == model_id) {
                            catalog.models.push(model_id.to_string());
                        }
                    }
                }
            }
            if catalog.default_model.is_none() {
                catalog.default_model = models_obj
                    .get("currentModelId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| catalog.models.first().cloned());
            }
        }
    }

    catalog
}

fn extract_config_option_values(option: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(items) = option.get("options").and_then(Value::as_array) else {
        return out;
    };
    for entry in items {
        if let Some(value) = entry
            .get("value")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !out.iter().any(|existing| existing == value) {
                out.push(value.to_string());
            }
        } else if let Some(group_items) = entry.get("options").and_then(Value::as_array) {
            for child in group_items {
                if let Some(value) = child
                    .get("value")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if !out.iter().any(|existing| existing == value) {
                        out.push(value.to_string());
                    }
                }
            }
        }
    }
    out
}
