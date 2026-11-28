//! Unified Agent Harness abstraction and process/session manager.
//!
//! Daily supports two runtime execution families under one Agent configuration:
//! - [`HarnessKind::DailyNative`]: runs `daily-agent-core` in-process with native plugin tools.
//! - External ACP harnesses (`AntigravityAcp`, `ClaudeAcp`, `CodexAcp`, `CustomAcp`):
//!   drive local ACP CLI binaries over JSON-RPC 2.0 stdio while exposing Daily plugins through
//!   the local MCP server (`mcp/mod.rs`) and projected `SKILL.md` skills (`skills.rs`).

pub(crate) mod acp_client;
pub(crate) mod acp_harness;
mod permissions;
pub(crate) mod probe;
mod prompt;
mod quirks;
#[cfg(test)]
mod tests;

pub(crate) use probe::probe_harness;

use crate::runtime::context::RuntimeContext;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use tokio::sync::oneshot;

pub const DEFAULT_NATIVE_HARNESS_ID: &str = "daily-native";
pub const DEFAULT_ANTIGRAVITY_HARNESS_ID: &str = "antigravity-acp";
pub const DEFAULT_CLAUDE_HARNESS_ID: &str = "claude-acp";
pub const DEFAULT_CODEX_HARNESS_ID: &str = "codex-acp";
pub const HARNESS_INTERACTION_EVENT_NAME: &str =
    daily_app_protocol::events::EVENT_HARNESS_INTERACTION;
pub const PRESET_THOUGHT_LEVELS: &[&str] = &["low", "medium", "high", "extra_high"];

pub fn preset_thought_levels() -> Vec<String> {
    PRESET_THOUGHT_LEVELS
        .iter()
        .map(|level| (*level).to_string())
        .collect()
}

static NEXT_INTERACTION_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum HarnessKind {
    #[default]
    DailyNative,
    AntigravityAcp,
    ClaudeAcp,
    CodexAcp,
    CustomAcp,
}

impl HarnessKind {
    pub fn is_acp(self) -> bool {
        !matches!(self, Self::DailyNative)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::DailyNative => "Daily Native",
            Self::AntigravityAcp => "Antigravity (ACP)",
            Self::ClaudeAcp => "Claude Code (ACP)",
            Self::CodexAcp => "Codex (ACP)",
            Self::CustomAcp => "Custom ACP",
        }
    }

    pub fn default_harness_id(self) -> &'static str {
        match self {
            Self::DailyNative => DEFAULT_NATIVE_HARNESS_ID,
            Self::AntigravityAcp => DEFAULT_ANTIGRAVITY_HARNESS_ID,
            Self::ClaudeAcp => DEFAULT_CLAUDE_HARNESS_ID,
            Self::CodexAcp => DEFAULT_CODEX_HARNESS_ID,
            Self::CustomAcp => "custom-acp",
        }
    }

    pub fn default_command_and_args(self) -> (String, Vec<String>) {
        match self {
            Self::DailyNative => (String::new(), Vec::new()),
            Self::AntigravityAcp => ("agy".into(), vec!["acp".into()]),
            Self::ClaudeAcp => ("claude-agent-acp".into(), Vec::new()),
            Self::CodexAcp => ("codex-acp".into(), Vec::new()),
            Self::CustomAcp => (String::new(), Vec::new()),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum HarnessPermissionMode {
    #[default]
    Supervised,
    AutoAcceptEdits,
    Auto,
    FullAccess,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase", default)]
pub struct HarnessConfig {
    pub id: String,
    pub name: String,
    pub kind: HarnessKind,
    pub enabled: bool,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub default_model: String,
    pub models: Vec<String>,
    pub thought_levels: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub default_thought_level: Option<String>,
    pub permission_mode: HarnessPermissionMode,
    pub expose_mcp: bool,
    pub project_skills: bool,
}

impl Default for HarnessConfig {
    fn default() -> Self {
        Self {
            id: DEFAULT_NATIVE_HARNESS_ID.into(),
            name: "Daily Native".into(),
            kind: HarnessKind::DailyNative,
            enabled: true,
            command: String::new(),
            args: Vec::new(),
            env: BTreeMap::new(),
            default_model: String::new(),
            models: Vec::new(),
            thought_levels: Vec::new(),
            default_thought_level: None,
            permission_mode: HarnessPermissionMode::Supervised,
            expose_mcp: true,
            project_skills: true,
        }
    }
}

impl HarnessConfig {
    pub fn normalized(mut self) -> Self {
        self.id = self.id.trim().to_string();
        if self.id.is_empty() {
            self.id = self.kind.default_harness_id().into();
        }
        self.name = self.name.trim().to_string();
        if self.name.is_empty() {
            self.name = self.kind.label().into();
        }
        self.command = self.command.trim().to_string();
        if self.command.is_empty() {
            let (default_cmd, default_args) = self.kind.default_command_and_args();
            self.command = default_cmd;
            if self.args.is_empty() {
                self.args = default_args;
            }
        }
        self.args = self
            .args
            .into_iter()
            .map(|a| a.trim().to_string())
            .filter(|a| !a.is_empty())
            .collect();
        self.env = self
            .env
            .into_iter()
            .filter_map(|(k, v)| {
                let key = k.trim().to_string();
                (!key.is_empty()).then_some((key, v))
            })
            .collect();
        self.models = dedupe_strings(self.models);
        self.default_model = self.default_model.trim().to_string();
        if !self.default_model.is_empty()
            && !self.models.is_empty()
            && !self.models.contains(&self.default_model)
        {
            self.default_model = self.models[0].clone();
        } else if self.default_model.is_empty() {
            if let Some(first) = self.models.first() {
                self.default_model = first.clone();
            }
        }
        self.thought_levels = dedupe_strings(self.thought_levels);
        if self.thought_levels.is_empty() {
            self.thought_levels = preset_thought_levels();
        }
        self.default_thought_level = self
            .default_thought_level
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        if let Some(ref level) = self.default_thought_level {
            if !self.thought_levels.is_empty() && !self.thought_levels.contains(level) {
                self.default_thought_level = self.thought_levels.first().cloned();
            }
        }
        self
    }
}

pub fn is_builtin_harness_id(id: &str) -> bool {
    matches!(
        id,
        DEFAULT_NATIVE_HARNESS_ID
            | DEFAULT_ANTIGRAVITY_HARNESS_ID
            | DEFAULT_CLAUDE_HARNESS_ID
            | DEFAULT_CODEX_HARNESS_ID
    )
}

pub fn default_harnesses() -> Vec<HarnessConfig> {
    vec![
        HarnessConfig {
            id: DEFAULT_NATIVE_HARNESS_ID.into(),
            name: "Daily Native".into(),
            kind: HarnessKind::DailyNative,
            enabled: true,
            command: String::new(),
            args: Vec::new(),
            env: BTreeMap::new(),
            default_model: String::new(),
            models: Vec::new(),
            thought_levels: preset_thought_levels(),
            default_thought_level: None,
            permission_mode: HarnessPermissionMode::Supervised,
            expose_mcp: false,
            project_skills: false,
        },
        HarnessConfig {
            id: DEFAULT_ANTIGRAVITY_HARNESS_ID.into(),
            name: "Antigravity (ACP)".into(),
            kind: HarnessKind::AntigravityAcp,
            enabled: true,
            command: "agy".into(),
            args: vec!["acp".into()],
            env: BTreeMap::new(),
            default_model: String::new(),
            models: Vec::new(),
            thought_levels: preset_thought_levels(),
            default_thought_level: None,
            permission_mode: HarnessPermissionMode::Supervised,
            expose_mcp: true,
            project_skills: true,
        },
        HarnessConfig {
            id: DEFAULT_CLAUDE_HARNESS_ID.into(),
            name: "Claude Code (ACP)".into(),
            kind: HarnessKind::ClaudeAcp,
            enabled: true,
            command: "claude-agent-acp".into(),
            args: Vec::new(),
            env: BTreeMap::new(),
            default_model: String::new(),
            models: Vec::new(),
            thought_levels: preset_thought_levels(),
            default_thought_level: None,
            permission_mode: HarnessPermissionMode::Supervised,
            expose_mcp: true,
            project_skills: true,
        },
        HarnessConfig {
            id: DEFAULT_CODEX_HARNESS_ID.into(),
            name: "Codex (ACP)".into(),
            kind: HarnessKind::CodexAcp,
            enabled: true,
            command: "codex-acp".into(),
            args: Vec::new(),
            env: BTreeMap::new(),
            default_model: String::new(),
            models: Vec::new(),
            thought_levels: preset_thought_levels(),
            default_thought_level: None,
            permission_mode: HarnessPermissionMode::Supervised,
            expose_mcp: true,
            project_skills: true,
        },
    ]
}

pub fn normalize_harnesses(overrides: Vec<HarnessConfig>) -> Vec<HarnessConfig> {
    let mut result = default_harnesses();
    for item in overrides {
        let normalized = item.normalized();
        if let Some(slot) = result
            .iter_mut()
            .find(|existing| existing.id == normalized.id)
        {
            // Preserve built-in kind identity for built-in IDs.
            let kind = if is_builtin_harness_id(&slot.id) {
                slot.kind
            } else {
                normalized.kind
            };
            *slot = HarnessConfig { kind, ..normalized }.normalized();
        } else {
            result.push(normalized);
        }
    }
    result
}

fn dedupe_strings(items: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for item in items {
        let trimmed = item.trim().to_string();
        if !trimmed.is_empty() && !out.contains(&trimmed) {
            out.push(trimmed);
        }
    }
    out
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct HarnessStatusView {
    pub id: String,
    pub kind: HarnessKind,
    pub available: bool,
    pub authenticated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub binary_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub agent_name: Option<String>,
    pub models: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub default_model: Option<String>,
    pub thought_levels: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub default_thought_level: Option<String>,
    pub supports_mcp_acp: bool,
    pub supports_mcp_http: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub auth_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub error: Option<String>,
}

impl HarnessStatusView {
    /// Seeds a baseline status view from `config` before live probing populates availability,
    /// auth, and model catalog fields.
    pub(crate) fn from_config(config: &HarnessConfig) -> Self {
        Self {
            id: config.id.clone(),
            kind: config.kind,
            available: false,
            authenticated: false,
            binary_path: None,
            version: None,
            agent_name: None,
            models: config.models.clone(),
            default_model: (!config.default_model.is_empty()).then(|| config.default_model.clone()),
            thought_levels: config.thought_levels.clone(),
            default_thought_level: config.default_thought_level.clone(),
            supports_mcp_acp: false,
            supports_mcp_http: false,
            auth_url: None,
            error: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct HarnessInteractionOption {
    pub option_id: String,
    pub name: String,
    pub kind: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct HarnessInteractionEvent {
    pub request_id: String,
    pub session_id: u64,
    pub turn_id: u64,
    pub harness_id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub raw_input: Option<Value>,
    pub options: Vec<HarnessInteractionOption>,
    pub resolved: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct RespondHarnessInteractionInput {
    pub request_id: String,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub option_id: Option<String>,
    #[serde(default)]
    pub cancelled: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct SaveHarnessConfigInput {
    pub config: HarnessConfig,
}

#[derive(Clone, Debug, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct DeleteHarnessConfigInput {
    pub id: String,
}

#[derive(Clone, Debug, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct ProbeHarnessInput {
    pub harness_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct HarnessAvailabilityView {
    pub id: String,
    pub kind: HarnessKind,
    pub binary_found: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub binary_path: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct SetDefaultHarnessInput {
    pub harness_id: String,
}

#[derive(Clone, Debug, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct SetSessionRuntimeInput {
    pub session_id: u64,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub harness_id: Option<String>,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub auth_config_id: Option<String>,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub model: Option<String>,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub thought_level: Option<String>,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub permission_mode: Option<HarnessPermissionMode>,
    #[serde(default)]
    pub persist_as_default: bool,
}

/// Fast local check for whether each harness binary exists on PATH (does not spawn processes).
pub fn check_harnesses_availability(harnesses: &[HarnessConfig]) -> Vec<HarnessAvailabilityView> {
    harnesses
        .iter()
        .map(|harness| {
            if !harness.kind.is_acp() {
                HarnessAvailabilityView {
                    id: harness.id.clone(),
                    kind: harness.kind,
                    binary_found: true,
                    binary_path: None,
                }
            } else {
                let path = resolve_executable(&harness.command);
                HarnessAvailabilityView {
                    id: harness.id.clone(),
                    kind: harness.kind,
                    binary_found: path.is_some(),
                    binary_path: path.map(|p| p.display().to_string()),
                }
            }
        })
        .collect()
}

/// Resolves an executable command across `~`, explicit paths, `PATH`, and common user/Homebrew
/// binary locations so desktop launches can locate locally installed ACP binaries.
pub(crate) fn resolve_executable(command: &str) -> Option<PathBuf> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }

    let expanded = if let Some(rest) = trimmed.strip_prefix("~/") {
        crate::util::home_dir().map(|home| home.join(rest))?
    } else {
        PathBuf::from(trimmed)
    };

    if trimmed.contains('/') || trimmed.contains('\\') {
        return is_executable_file(&expanded).then_some(expanded);
    }

    let search_dirs = crate::util::augmented_path_dirs();

    for dir in search_dirs {
        let candidate = dir.join(trimmed);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            for ext in ["exe", "cmd", "bat"] {
                let candidate_ext = dir.join(format!("{trimmed}.{ext}"));
                if is_executable_file(&candidate_ext) {
                    return Some(candidate_ext);
                }
            }
        }
    }

    None
}

fn is_executable_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .map(|meta| meta.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

struct PendingInteraction {
    event: HarnessInteractionEvent,
    tx: oneshot::Sender<Option<String>>,
}

#[derive(Default)]
pub(crate) struct HarnessManager {
    pending_interactions: Mutex<HashMap<String, PendingInteraction>>,
}

impl HarnessManager {
    pub(crate) fn register_interaction(
        &self,
        mut event: HarnessInteractionEvent,
    ) -> Result<(HarnessInteractionEvent, oneshot::Receiver<Option<String>>), String> {
        let seq = NEXT_INTERACTION_ID.fetch_add(1, Ordering::Relaxed);
        event.request_id = format!("hint-{}-{seq}", crate::util::unique_stamp());
        let (tx, rx) = oneshot::channel();
        let mut guard = self
            .pending_interactions
            .lock()
            .map_err(|_| "Harness interaction table is unavailable.".to_string())?;
        guard.insert(
            event.request_id.clone(),
            PendingInteraction {
                event: event.clone(),
                tx,
            },
        );
        Ok((event, rx))
    }

    pub(crate) fn interactions(
        &self,
        session_id: u64,
    ) -> Result<Vec<HarnessInteractionEvent>, String> {
        let guard = self
            .pending_interactions
            .lock()
            .map_err(|_| "Harness interaction table is unavailable.".to_string())?;
        let mut events: Vec<_> = guard
            .values()
            .filter(|pending| pending.event.session_id == session_id)
            .map(|pending| pending.event.clone())
            .collect();
        events.sort_by(|a, b| a.request_id.cmp(&b.request_id));
        Ok(events)
    }

    pub(crate) fn respond_interaction(
        &self,
        app: &RuntimeContext,
        input: RespondHarnessInteractionInput,
    ) -> Result<Value, String> {
        let pending = self
            .pending_interactions
            .lock()
            .map_err(|_| "Harness interaction table is unavailable.".to_string())?
            .remove(&input.request_id)
            .ok_or("This permission request is no longer pending.")?;
        let selected = input.option_id.filter(|id| {
            !input.cancelled
                && pending
                    .event
                    .options
                    .iter()
                    .any(|option| option.option_id == *id)
        });
        let _ = pending.tx.send(selected);
        emit_resolved(app, pending.event);
        Ok(json!({ "ok": true }))
    }

    pub(crate) fn cancel_turn_interactions(
        &self,
        app: &RuntimeContext,
        session_id: u64,
        turn_id: u64,
    ) {
        let removed: Vec<PendingInteraction> = {
            let Ok(mut guard) = self.pending_interactions.lock() else {
                return;
            };
            let ids: Vec<String> = guard
                .iter()
                .filter(|(_, item)| {
                    item.event.session_id == session_id && item.event.turn_id == turn_id
                })
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter().filter_map(|id| guard.remove(&id)).collect()
        };
        for pending in removed {
            let _ = pending.tx.send(None);
            emit_resolved(app, pending.event);
        }
    }

    pub(crate) fn shutdown_all(&self) {
        if let Ok(mut guard) = self.pending_interactions.lock() {
            for (_, pending) in guard.drain() {
                let _ = pending.tx.send(None);
            }
        }
    }
}

fn emit_resolved(app: &RuntimeContext, mut event: HarnessInteractionEvent) {
    event.resolved = true;
    event.raw_input = None;
    event.options.clear();
    crate::runtime::events::emit_interaction(app, event);
}
