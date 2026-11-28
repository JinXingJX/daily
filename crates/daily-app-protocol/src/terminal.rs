//! Canonical terminal session, scrollback, saved history, and quota wire DTOs
//! shared by `daily-desktop-runtime` and `daily-desktop-gpui`.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalStatus {
    Running,
    Exited,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalProgram {
    #[default]
    Shell,
    Codex,
    Claude,
}

impl TerminalProgram {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Codex => "codex",
            Self::Claude => "claude",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalSessionView {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub shell: String,
    pub cols: u16,
    pub rows: u16,
    pub status: TerminalStatus,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default)]
    pub program: TerminalProgram,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedTerminal {
    pub session_id: String,
    pub project_id: String,
    pub cwd: String,
    pub title: String,
    pub program: TerminalProgram,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalHistoryView {
    #[serde(default)]
    pub id: String,
    pub data_base64: String,
    pub start_offset: u64,
    pub end_offset: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalOutputEvent {
    pub id: String,
    pub start_offset: u64,
    pub data_base64: String,
}

impl TerminalOutputEvent {
    pub fn end_offset(&self) -> u64 {
        let padding = usize::from(self.data_base64.ends_with('='))
            + usize::from(self.data_base64.ends_with("=="));
        self.start_offset + (self.data_base64.len() / 4 * 3).saturating_sub(padding) as u64
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaWindow {
    pub used_percent: f64,
    #[serde(default)]
    pub window_duration_mins: Option<u64>,
    #[serde(default)]
    pub resets_at: Option<u64>,
}

impl QuotaWindow {
    pub fn label(&self) -> String {
        match self.window_duration_mins {
            Some(300) => "5 小时".into(),
            Some(10_080) => "本周".into(),
            Some(minutes) if minutes % 60 == 0 => format!("{} 小时", minutes / 60),
            Some(minutes) => format!("{minutes} 分钟"),
            None => "额度".into(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeQuota {
    pub updated_at: u64,
    pub windows: Vec<QuotaWindow>,
}
