use crate::fs_utils::{atomic_write_private, read_limited_utf8, sandbox::resolve_sandboxed_path};
use crate::terminal::TerminalProgram;
use crate::util::unix_timestamp;
use serde::{Deserialize, Serialize};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

const HISTORY_FILE: &str = ".daily/terminal-sessions.json";

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SavedTerminal {
    pub session_id: String,
    pub project_id: String,
    pub cwd: String,
    pub title: String,
    pub program: TerminalProgram,
}

pub(crate) fn load(root: &Path) -> Result<Vec<SavedTerminal>, String> {
    let path = resolve_sandboxed_path(root, HISTORY_FILE)?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    let contents = read_limited_utf8(&path, 1024 * 1024, "Terminal session history")?;
    serde_json::from_str(&contents)
        .map_err(|error| format!("Invalid terminal session history: {error}"))
}

pub(crate) fn remember(root: &Path, entry: SavedTerminal) -> Result<(), String> {
    let path = resolve_sandboxed_path(root, HISTORY_FILE)?;
    let mut history = load(root)?;
    history.retain(|item| item.program != entry.program || item.session_id != entry.session_id);
    history.insert(0, entry);
    history.truncate(200);
    atomic_write_private(
        &path,
        serde_json::to_vec(&history).map_err(|e| e.to_string())?,
    )
}

pub(crate) fn create_claude_id() -> Result<String, String> {
    use std::fmt::Write;
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|error| format!("Could not create terminal session id: {error}"))?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut id = String::with_capacity(36);
    for (index, byte) in bytes.into_iter().enumerate() {
        if [4, 6, 8, 10].contains(&index) {
            id.push('-');
        }
        write!(id, "{byte:02x}").expect("infallible string write");
    }
    Ok(id)
}

pub(crate) fn validate_session_id(value: &str) -> bool {
    (8..=128).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

#[derive(Deserialize)]
struct ClaudeStatus {
    rate_limits: Option<ClaudeLimits>,
}

#[derive(Deserialize)]
struct ClaudeLimits {
    five_hour: Option<ClaudeLimit>,
    seven_day: Option<ClaudeLimit>,
}

#[derive(Deserialize)]
struct ClaudeLimit {
    used_percentage: f64,
    resets_at: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ClaudeQuota {
    updated_at: u64,
    windows: Vec<ClaudeQuotaWindow>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeQuotaWindow {
    used_percent: f64,
    window_duration_mins: u32,
    resets_at: u64,
}

pub(crate) fn status_path(root: &Path, token: &str) -> Result<PathBuf, String> {
    resolve_sandboxed_path(root, &format!(".daily/terminal-status/{token}.json"))
}

pub(crate) fn claude_status_command() -> Result<String, String> {
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let path = executable
        .to_str()
        .ok_or("Daily executable path is not UTF-8")?;
    if cfg!(windows) {
        if path.contains(['%', '!', '"', '\r', '\n']) {
            return Err("Daily executable path cannot be passed to the Claude status line".into());
        }
        Ok(format!("\"{path}\" --claude-statusline"))
    } else {
        Ok(format!(
            "'{}' --claude-statusline",
            path.replace('\'', "'\\''")
        ))
    }
}

pub fn write_claude_statusline() -> Result<(), String> {
    let token =
        std::env::var("DAILY_CLAUDE_STATUS_TOKEN").map_err(|_| "Missing Claude status token")?;
    if !validate_session_id(&token) {
        return Err("Invalid Claude status token".into());
    }
    let root = std::env::var_os("DAILY_CLAUDE_STATUS_ROOT")
        .ok_or("Missing workspace for Claude status")?;
    let path = status_path(Path::new(&root), &token)?;
    let mut input = Vec::new();
    io::stdin()
        .take(256 * 1024)
        .read_to_end(&mut input)
        .map_err(|e| e.to_string())?;
    let status: ClaudeStatus = serde_json::from_slice(&input).map_err(|e| e.to_string())?;
    let windows = status
        .rate_limits
        .map(|limits| {
            [(limits.five_hour, 300), (limits.seven_day, 10_080)]
                .into_iter()
                .filter_map(|(limit, window_duration_mins)| {
                    let limit = limit?;
                    (0.0..=100.0)
                        .contains(&limit.used_percentage)
                        .then_some(ClaudeQuotaWindow {
                            used_percent: limit.used_percentage,
                            window_duration_mins,
                            resets_at: limit.resets_at,
                        })
                })
                .collect()
        })
        .unwrap_or_default();
    let quota = ClaudeQuota {
        updated_at: unix_timestamp(),
        windows,
    };
    atomic_write_private(
        &path,
        serde_json::to_vec(&quota).map_err(|e| e.to_string())?,
    )
}

pub(crate) fn claude_quota(root: &Path, token: &str) -> Result<Option<ClaudeQuota>, String> {
    let path = status_path(root, token)?;
    if !path.exists() {
        return Ok(None);
    }
    let raw = read_limited_utf8(&path, 16 * 1024, "Claude quota")?;
    let mut quota: ClaudeQuota = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    quota
        .windows
        .retain(|window| window.resets_at > unix_timestamp());
    Ok(Some(quota))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_ids_are_safe_positional_cli_arguments() {
        let generated = create_claude_id().unwrap();
        assert_eq!(generated.len(), 36);
        assert_eq!(&generated[14..15], "4");
        assert!(validate_session_id(&generated));
        assert!(validate_session_id("thr_abcde123"));
        assert!(!validate_session_id("--unexpected-arg"));
        assert!(!validate_session_id("session/path"));
    }
}
