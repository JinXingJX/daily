use crate::agent::AgentStore;
use crate::runtime::context::{EventCallback, RuntimeContext};
use crate::state::validate_name;
use crate::terminal_sessions::{self, SavedTerminal};
use crate::util::unix_timestamp;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const MAX_TERMINAL_SESSIONS: usize = 16;
const MAX_TERMINAL_WRITE_BYTES: usize = 64 * 1024;
const MAX_SCROLLBACK_BYTES: usize = 256 * 1024;
const DEFAULT_COLS: u16 = 100;
const DEFAULT_ROWS: u16 = 30;
const MIN_COLS: u16 = 20;
const MAX_COLS: u16 = 500;
const MIN_ROWS: u16 = 5;
const MAX_ROWS: u16 = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TerminalStatus {
    Running,
    Exited,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum TerminalProgram {
    #[default]
    Shell,
    Codex,
    Claude,
}

impl TerminalProgram {
    fn command(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Shell => None,
            Self::Codex => Some(("codex", "Codex")),
            Self::Claude => Some(("claude", "Claude Code")),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct TerminalSessionView {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub shell: String,
    pub cols: u16,
    pub rows: u16,
    pub status: TerminalStatus,
    pub exit_code: Option<i32>,
    pub created_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub project_id: Option<String>,
    pub program: TerminalProgram,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub session_id: Option<String>,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct CreateTerminalInput {
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub cwd: Option<String>,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub title: Option<String>,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub cols: Option<u16>,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub rows: Option<u16>,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub project_id: Option<String>,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub program: Option<TerminalProgram>,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub resume_id: Option<String>,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct TerminalWriteInput {
    pub id: String,
    pub data: String,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct TerminalResizeInput {
    pub id: String,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct TerminalIdInput {
    pub id: String,
}

#[derive(Clone, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct TerminalHistoryView {
    pub id: String,
    pub data_base64: String,
    pub start_offset: u64,
    pub end_offset: u64,
}

#[derive(Default)]
struct Scrollback {
    bytes: VecDeque<u8>,
    end_offset: u64,
}

impl Scrollback {
    fn append(&mut self, bytes: &[u8]) -> u64 {
        let start_offset = self.end_offset;
        self.end_offset += bytes.len() as u64;
        let bytes = &bytes[bytes.len().saturating_sub(MAX_SCROLLBACK_BYTES)..];
        let overflow = (self.bytes.len() + bytes.len()).saturating_sub(MAX_SCROLLBACK_BYTES);
        self.bytes.drain(..overflow);
        self.bytes.extend(bytes);
        start_offset
    }
}

struct TerminalRuntimeState {
    cols: u16,
    rows: u16,
    status: TerminalStatus,
    exit_code: Option<i32>,
}

struct TerminalHandle {
    id: String,
    order: u64,
    title: String,
    cwd: String,
    shell: String,
    created_at: u64,
    project_id: Option<String>,
    program: TerminalProgram,
    session_id: Option<String>,
    status_token: Option<String>,
    runtime: Mutex<TerminalRuntimeState>,
    writer: Mutex<Box<dyn Write + Send>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    scrollback: Mutex<Scrollback>,
}

impl TerminalHandle {
    fn view(&self) -> TerminalSessionView {
        let runtime = self
            .runtime
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        TerminalSessionView {
            id: self.id.clone(),
            title: self.title.clone(),
            cwd: self.cwd.clone(),
            shell: self.shell.clone(),
            cols: runtime.cols,
            rows: runtime.rows,
            status: runtime.status,
            exit_code: runtime.exit_code,
            created_at: self.created_at,
            project_id: self.project_id.clone(),
            program: self.program,
            session_id: self.session_id.clone(),
        }
    }

    fn append_scrollback(&self, bytes: &[u8]) -> u64 {
        self.scrollback
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .append(bytes)
    }

    fn terminate(&self) {
        if let Ok(mut killer) = self.killer.lock() {
            let _ = killer.kill();
        }
    }
}

#[derive(Default)]
pub struct TerminalManager {
    sessions: Mutex<HashMap<String, Arc<TerminalHandle>>>,
    next_id: AtomicU64,
}

impl Drop for TerminalManager {
    fn drop(&mut self) {
        self.close_all();
    }
}

impl TerminalManager {
    pub fn list(&self) -> Result<Vec<TerminalSessionView>, String> {
        let sessions = self
            .sessions
            .lock()
            .map_err(|_| "Terminal sessions are unavailable.".to_string())?;
        let mut items = sessions.values().collect::<Vec<_>>();
        items.sort_by_key(|handle| handle.order);
        Ok(items.into_iter().map(|handle| handle.view()).collect())
    }

    pub fn create(
        &self,
        app: RuntimeContext,
        store: &AgentStore,
        input: CreateTerminalInput,
    ) -> Result<TerminalSessionView, String> {
        self.create_for_workspace(
            &store.project_root,
            |id| {
                store
                    .state
                    .lock()
                    .map_err(|_| "Projects are unavailable.")?
                    .projects
                    .iter()
                    .find(|project| project.id == id)
                    .map(|project| project.path.clone())
                    .ok_or_else(|| {
                        "Select a registered project before starting an agent terminal.".into()
                    })
            },
            app.emit_event,
            input,
        )
    }

    pub(crate) fn create_for_workspace(
        &self,
        workspace: &Path,
        find_project: impl FnOnce(&str) -> Result<String, String>,
        emit: Arc<EventCallback>,
        input: CreateTerminalInput,
    ) -> Result<TerminalSessionView, String> {
        let mut sessions = self
            .sessions
            .lock()
            .map_err(|_| "Terminal sessions are unavailable.".to_string())?;
        if sessions.len() >= MAX_TERMINAL_SESSIONS {
            return Err(format!(
                "At most {MAX_TERMINAL_SESSIONS} terminal sessions can be open at once."
            ));
        }

        let project_id = input
            .project_id
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        let program = input.program.unwrap_or_default();
        let resume_id = input.resume_id.as_deref();
        if let Some(id) = resume_id {
            if program == TerminalProgram::Shell || !terminal_sessions::validate_session_id(id) {
                return Err("Invalid CLI session ID.".into());
            }
            if sessions.values().any(|handle| {
                handle.program == program
                    && handle.session_id.as_deref() == Some(id)
                    && handle.view().status == TerminalStatus::Running
            }) {
                return Err("This CLI session is already open.".into());
            }
        }
        let session_id = match (program, resume_id) {
            (_, Some(id)) => Some(id.to_owned()),
            (TerminalProgram::Claude, None) => Some(terminal_sessions::create_claude_id()?),
            _ => None,
        };
        let status_token = (program == TerminalProgram::Claude)
            .then(terminal_sessions::create_claude_id)
            .transpose()?;
        let cwd = if program.command().is_some() {
            let project_id = project_id
                .as_deref()
                .ok_or("Select a registered project before starting an agent terminal.")?;
            let project = find_project(project_id)?;
            resolve_project_terminal_cwd(workspace, &project, input.cwd.as_deref())?
        } else {
            resolve_terminal_cwd(workspace, input.cwd.as_deref())?
        };
        let cwd_display = cwd.display().to_string();

        let order = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let id = format!("term-{order}");
        let program_label = program.command().map_or("Terminal", |(_, label)| label);
        let default_title = cwd
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.trim().is_empty())
            .map(|name| format!("{program_label} · {name}"))
            .unwrap_or_else(|| format!("{program_label} {order}"));
        let title = input
            .title
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or(default_title);
        validate_name(&title, "Terminal title")?;

        let cols = input.cols.unwrap_or(DEFAULT_COLS).clamp(MIN_COLS, MAX_COLS);
        let rows = input.rows.unwrap_or(DEFAULT_ROWS).clamp(MIN_ROWS, MAX_ROWS);
        let shell_program = match program.command() {
            Some((command, label)) => crate::harness::resolve_executable(command)
                .ok_or_else(|| format!("Could not find {label}. Install its CLI and try again."))?,
            None => PathBuf::from(default_shell()),
        };
        let shell_label = Path::new(&shell_program)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or(program_label)
            .to_string();

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| format!("Failed to open terminal PTY: {error}"))?;

        let mut cmd = CommandBuilder::new(&shell_program);
        match (program, resume_id) {
            (TerminalProgram::Codex, Some(id)) => cmd.args(["resume", id]),
            (TerminalProgram::Claude, Some(id)) => cmd.args(["--resume", id]),
            (TerminalProgram::Claude, None) => cmd.args([
                "--session-id",
                session_id.as_deref().expect("Claude session id"),
            ]),
            _ => {}
        }
        if let Some(token) = &status_token {
            let settings = json!({"statusLine": {
                "type": "command",
                "command": terminal_sessions::claude_status_command()?,
            }});
            cmd.args(["--settings", &settings.to_string()]);
            cmd.env("DAILY_CLAUDE_STATUS_ROOT", workspace);
            cmd.env("DAILY_CLAUDE_STATUS_TOKEN", token);
        }
        cmd.cwd(&cwd);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");

        let mut child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|error| format!("Failed to launch {}: {error}", shell_program.display()))?;
        drop(pair.slave);

        let writer = pair
            .master
            .take_writer()
            .map_err(|error| format!("Failed to attach terminal writer: {error}"))?;
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|error| format!("Failed to attach terminal reader: {error}"))?;
        let killer = child.clone_killer();

        let handle = Arc::new(TerminalHandle {
            id: id.clone(),
            order,
            title,
            cwd: cwd_display,
            shell: shell_label,
            created_at: unix_timestamp(),
            project_id,
            program,
            session_id,
            status_token,
            runtime: Mutex::new(TerminalRuntimeState {
                cols,
                rows,
                status: TerminalStatus::Running,
                exit_code: None,
            }),
            writer: Mutex::new(writer),
            master: Mutex::new(pair.master),
            killer: Mutex::new(killer),
            scrollback: Mutex::new(Scrollback::default()),
        });

        if let Some((session_id, project_id)) =
            handle.session_id.as_ref().zip(handle.project_id.as_ref())
        {
            if let Err(error) = terminal_sessions::remember(
                workspace,
                SavedTerminal {
                    session_id: session_id.clone(),
                    project_id: project_id.clone(),
                    cwd: handle.cwd.clone(),
                    title: handle.title.clone(),
                    program,
                },
            ) {
                handle.terminate();
                let _ = child.wait();
                return Err(error);
            }
        }
        sessions.insert(id.clone(), handle.clone());
        drop(sessions);

        let thread_handle = handle.clone();
        let thread_emit = emit.clone();
        let thread_id = id.clone();
        std::thread::Builder::new()
            .name(format!("daily-pty-{order}"))
            .spawn(move || {
                let mut buf = [0u8; 8192];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let chunk = &buf[..n];
                            let start_offset = thread_handle.append_scrollback(chunk);
                            let _ = thread_emit(
                                "terminal://output",
                                json!({
                                    "id": thread_id,
                                    "dataBase64": STANDARD.encode(chunk),
                                    "startOffset": start_offset,
                                }),
                            );
                        }
                    }
                }
                let exit_code = child
                    .wait()
                    .ok()
                    .and_then(|status| i32::try_from(status.exit_code()).ok());
                if let Ok(mut runtime) = thread_handle.runtime.lock() {
                    runtime.status = TerminalStatus::Exited;
                    runtime.exit_code = exit_code;
                }
                let _ = thread_emit(
                    "terminal://exit",
                    json!({
                        "id": thread_id,
                        "exitCode": exit_code,
                    }),
                );
                let _ = thread_emit("terminal://changed", json!({ "id": thread_id }));
            })
            .map_err(|error| format!("Failed to start terminal reader thread: {error}"))?;

        let view = handle.view();
        let _ = emit("terminal://changed", json!({ "id": view.id }));
        Ok(view)
    }

    pub fn write(&self, input: TerminalWriteInput) -> Result<Value, String> {
        if input.data.len() > MAX_TERMINAL_WRITE_BYTES {
            return Err(format!(
                "Terminal write exceeds the {MAX_TERMINAL_WRITE_BYTES} byte limit."
            ));
        }
        let handle = self.get(&input.id)?;
        {
            let runtime = handle
                .runtime
                .lock()
                .map_err(|_| "Terminal state is unavailable.".to_string())?;
            if runtime.status == TerminalStatus::Exited {
                return Err("Terminal session has already exited.".into());
            }
        }
        let mut writer = handle
            .writer
            .lock()
            .map_err(|_| "Terminal writer is unavailable.".to_string())?;
        writer
            .write_all(input.data.as_bytes())
            .and_then(|_| writer.flush())
            .map_err(|error| format!("Failed to write to terminal {}: {error}", input.id))?;
        Ok(json!({ "ok": true }))
    }

    pub fn resize(&self, input: TerminalResizeInput) -> Result<Value, String> {
        let handle = self.get(&input.id)?;
        let cols = input.cols.clamp(MIN_COLS, MAX_COLS);
        let rows = input.rows.clamp(MIN_ROWS, MAX_ROWS);
        let master = handle
            .master
            .lock()
            .map_err(|_| "Terminal master is unavailable.".to_string())?;
        master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| format!("Failed to resize terminal {}: {error}", input.id))?;
        if let Ok(mut runtime) = handle.runtime.lock() {
            runtime.cols = cols;
            runtime.rows = rows;
        }
        Ok(json!({ "cols": cols, "rows": rows }))
    }

    pub fn history(&self, input: TerminalIdInput) -> Result<TerminalHistoryView, String> {
        let handle = self.get(&input.id)?;
        let scrollback = handle
            .scrollback
            .lock()
            .map_err(|_| "Terminal history is unavailable.".to_string())?;
        let (first, second) = scrollback.bytes.as_slices();
        let mut bytes = Vec::with_capacity(scrollback.bytes.len());
        bytes.extend_from_slice(first);
        bytes.extend_from_slice(second);
        Ok(TerminalHistoryView {
            id: handle.id.clone(),
            data_base64: STANDARD.encode(bytes),
            start_offset: scrollback.end_offset - scrollback.bytes.len() as u64,
            end_offset: scrollback.end_offset,
        })
    }

    pub fn close(&self, app: &RuntimeContext, input: TerminalIdInput) -> Result<Value, String> {
        self.close_with(&*app.emit_event, input)
    }

    pub(crate) fn close_with(
        &self,
        emit: &EventCallback,
        input: TerminalIdInput,
    ) -> Result<Value, String> {
        let removed = self
            .sessions
            .lock()
            .map_err(|_| "Terminal sessions are unavailable.".to_string())?
            .remove(&input.id);
        let Some(handle) = removed else {
            return Err("Terminal session was not found.".into());
        };
        handle.terminate();
        let _ = emit("terminal://changed", json!({ "id": input.id }));
        Ok(json!({ "ok": true }))
    }

    pub fn close_all(&self) {
        if let Ok(mut sessions) = self.sessions.lock() {
            for (_, handle) in sessions.drain() {
                handle.terminate();
            }
        }
    }

    pub(crate) fn claude_quota(
        &self,
        workspace: &Path,
        input: TerminalIdInput,
    ) -> Result<Option<terminal_sessions::ClaudeQuota>, String> {
        let handle = self.get(&input.id)?;
        handle
            .status_token
            .as_deref()
            .map(|token| terminal_sessions::claude_quota(workspace, token))
            .transpose()
            .map(Option::flatten)
    }

    fn get(&self, id: &str) -> Result<Arc<TerminalHandle>, String> {
        self.sessions
            .lock()
            .map_err(|_| "Terminal sessions are unavailable.".to_string())?
            .get(id)
            .cloned()
            .ok_or_else(|| "Terminal session was not found.".to_string())
    }
}

fn resolve_project_terminal_cwd(
    workspace: &Path,
    project: &str,
    requested: Option<&str>,
) -> Result<PathBuf, String> {
    let root = resolve_terminal_cwd(workspace, Some(project))?;
    let path = resolve_terminal_cwd(workspace, requested.or(Some(project)))?;
    if !path.starts_with(&root) {
        return Err("The terminal folder is outside the selected project.".into());
    }
    Ok(path)
}

fn resolve_terminal_cwd(workspace: &Path, requested: Option<&str>) -> Result<PathBuf, String> {
    if let Some(raw) = requested.map(str::trim).filter(|value| !value.is_empty()) {
        let canonical = std::fs::canonicalize(Path::new(raw))
            .map_err(|error| format!("Failed to resolve terminal directory {raw}: {error}"))?;
        if !canonical.is_dir() {
            return Err(format!(
                "Terminal directory is not a folder: {}",
                canonical.display()
            ));
        }
        return Ok(canonical);
    }
    if let Some(home) = crate::util::home_dir() {
        if home.is_dir() {
            return Ok(home);
        }
    }
    Ok(workspace.to_path_buf())
}

fn default_shell() -> String {
    #[cfg(windows)]
    {
        if let Ok(shell) = std::env::var("COMSPEC") {
            let trimmed = shell.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        "powershell.exe".to_string()
    }
    #[cfg(not(windows))]
    {
        if let Ok(shell) = std::env::var("SHELL") {
            let trimmed = shell.trim();
            if !trimmed.is_empty() && Path::new(trimmed).exists() {
                return trimmed.to_string();
            }
        }
        if Path::new("/bin/zsh").exists() {
            "/bin/zsh".to_string()
        } else {
            "/bin/sh".to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::DailyRuntime;
    use std::time::Duration;

    #[test]
    fn terminal_pty_spawn_write_resize_history_and_close() {
        let runtime = DailyRuntime::test_runtime();
        let temp_dir = std::env::temp_dir().join(format!(
            "daily-terminal-test-{}",
            crate::util::unique_stamp()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let canonical_dir = temp_dir.canonicalize().unwrap();

        let created = runtime
            .handle
            .store
            .terminals
            .create(
                runtime.handle.clone(),
                &runtime.handle.store,
                CreateTerminalInput {
                    cwd: Some(temp_dir.display().to_string()),
                    title: Some("Test Shell".into()),
                    cols: Some(80),
                    rows: Some(24),
                    project_id: None,
                    program: None,
                    resume_id: None,
                },
            )
            .expect("terminal should spawn");
        assert_eq!(created.title, "Test Shell");
        assert_eq!(created.cwd, canonical_dir.display().to_string());
        assert_eq!(created.cols, 80);
        assert_eq!(created.rows, 24);
        assert_eq!(created.status, TerminalStatus::Running);

        runtime
            .handle
            .store
            .terminals
            .resize(TerminalResizeInput {
                id: created.id.clone(),
                cols: 120,
                rows: 40,
            })
            .expect("resize should succeed");
        let listed = runtime.handle.store.terminals.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].cols, 120);
        assert_eq!(listed[0].rows, 40);

        runtime
            .handle
            .store
            .terminals
            .write(TerminalWriteInput {
                id: created.id.clone(),
                data: "echo daily-pty-ok\n".into(),
            })
            .expect("write should succeed");

        let mut output = String::new();
        for _ in 0..40 {
            let history = runtime
                .handle
                .store
                .terminals
                .history(TerminalIdInput {
                    id: created.id.clone(),
                })
                .unwrap();
            let decoded = STANDARD.decode(history.data_base64).unwrap();
            output = String::from_utf8_lossy(&decoded).into_owned();
            if output.contains("daily-pty-ok") {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            output.contains("daily-pty-ok"),
            "expected PTY output to contain marker, got: {output:?}"
        );

        runtime
            .handle
            .store
            .terminals
            .close(
                &runtime.handle,
                TerminalIdInput {
                    id: created.id.clone(),
                },
            )
            .expect("close should succeed");
        assert!(runtime.handle.store.terminals.list().unwrap().is_empty());

        let _ = std::fs::remove_dir_all(temp_dir);
        let _ = std::fs::remove_dir_all(runtime.project_root());
    }
}
