use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub revision: u64,
    pub workspace: Workspace,
    pub settings: Settings,
    pub plugins: Plugins,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    pub root_id: u64,
    pub active_session_id: Option<u64>,
    pub nodes: Vec<Node>,
    pub projects: Vec<Project>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Node {
    pub id: u64,
    pub name: String,
    pub session_id: Option<u64>,
    pub project_id: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub path: String,
    pub checkouts: Vec<ProjectCheckout>,
}

#[derive(Clone, Deserialize)]
pub struct ProjectCheckout {
    pub id: String,
    pub branch: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub id: u64,
    pub project_id: Option<String>,
    pub checkout_id: Option<String>,
    pub title: String,
    pub messages: Vec<Message>,
    pub turns: Vec<Turn>,
    pub has_running_turn: bool,
    pub harness_id: Option<String>,
    pub model: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub id: u64,
    pub turn_id: Option<u64>,
    pub role: String,
    pub content: String,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Turn {
    pub id: u64,
    #[serde(default)]
    pub acp_session_start: Option<AcpSessionStart>,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub response: String,
    #[serde(default)]
    pub strategy: String,
    pub status: String,
    #[serde(default)]
    pub partial_response: String,
    #[serde(default)]
    pub steps: Vec<DecisionStep>,
    #[serde(default)]
    pub event_views: Vec<AgentEventView>,
    #[serde(default)]
    pub agent_name: Option<String>,
    #[serde(default)]
    pub pending_async_tool: Option<PendingAsyncToolState>,
    #[serde(default)]
    pub usage: Option<ModelUsage>,
    #[serde(default)]
    pub error_code: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecisionStep {
    #[serde(default)]
    pub selected_action: String,
    #[serde(default)]
    pub rationale: String,
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub tool_input: Option<String>,
    #[serde(default)]
    pub observation: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentEventView {
    pub id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub ply: Option<usize>,
    #[serde(default)]
    pub tool_id: Option<String>,
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub metadata: serde_json::Value,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingAsyncToolState {
    #[serde(default)]
    pub tool_id: String,
    #[serde(default)]
    pub tool_name: String,
    #[serde(default)]
    pub rationale: String,
    #[serde(default)]
    pub input: serde_json::Value,
    #[serde(default)]
    pub pending_message: String,
}

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelUsage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentEventViewMergeStrategy {
    Replace,
    AppendContent,
    Update,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentEventViewPatch {
    pub view: AgentEventView,
    pub merge: AgentEventViewMergeStrategy,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpSessionStart {
    New,
    Resumed,
    NewWithHistory,
}

impl AcpSessionStart {
    pub fn label(self) -> &'static str {
        match self {
            Self::New => "ACP 新会话",
            Self::Resumed => "ACP 已恢复原会话",
            Self::NewWithHistory => "ACP 已带入历史并开启新会话",
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionUpdate {
    Changed { revision: u64 },
    InteractionsChanged,
    Delta { delta: Box<TurnDelta> },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSnapshot {
    pub revision: u64,
    pub session: Session,
    #[serde(default)]
    pub harness_interactions: Vec<Interaction>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnDelta {
    pub revision: u64,
    previous_session_revision: u64,
    session_id: u64,
    turn_id: u64,
    turn_patch: TurnPatch,
    message_appends: Vec<Message>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TurnPatch {
    acp_session_start: Option<AcpSessionStart>,
    status: Option<String>,
    strategy: Option<String>,
    response: Option<String>,
    partial_response: Option<String>,
    partial_response_append: Option<String>,
    #[serde(default)]
    clear_partial_response: bool,
    pending_async_tool: Option<PendingAsyncToolState>,
    #[serde(default)]
    clear_pending_async_tool: bool,
    steps: Option<Vec<DecisionStep>>,
    #[serde(default)]
    steps_append: Vec<DecisionStep>,
    #[serde(default)]
    event_view_patches: Vec<AgentEventViewPatch>,
    usage: Option<ModelUsage>,
    error_code: Option<String>,
}

pub trait Revision {
    fn revision(&self) -> u64;
}

impl Revision for Snapshot {
    fn revision(&self) -> u64 {
        self.revision
    }
}

impl Revision for SessionSnapshot {
    fn revision(&self) -> u64 {
        self.revision
    }
}

pub fn accept_snapshot<T: Revision>(current: &mut Option<T>, incoming: T) -> bool {
    if current
        .as_ref()
        .is_some_and(|snapshot| snapshot.revision() >= incoming.revision())
    {
        return false;
    }
    *current = Some(incoming);
    true
}

pub enum DeltaOutcome {
    Applied,
    Ignored,
    NeedsSnapshot,
}

impl SessionSnapshot {
    pub fn apply(&mut self, delta: TurnDelta) -> DeltaOutcome {
        if delta.revision <= self.revision {
            return DeltaOutcome::Ignored;
        }
        if delta.previous_session_revision > self.revision || delta.session_id != self.session.id {
            return DeltaOutcome::NeedsSnapshot;
        }

        let revision = delta.revision;
        if !self.session.apply(delta) {
            return DeltaOutcome::NeedsSnapshot;
        }
        self.revision = revision;
        DeltaOutcome::Applied
    }
}

impl Session {
    fn apply(&mut self, delta: TurnDelta) -> bool {
        let Some(turn) = self.turns.iter_mut().find(|turn| turn.id == delta.turn_id) else {
            return false;
        };

        if let Some(start) = delta.turn_patch.acp_session_start {
            turn.acp_session_start = Some(start);
        }
        if let Some(status) = delta.turn_patch.status {
            turn.status = status;
        }
        if let Some(strategy) = delta.turn_patch.strategy {
            turn.strategy = strategy;
        }
        if let Some(response) = delta.turn_patch.response {
            turn.response = response;
        }
        if delta.turn_patch.clear_partial_response {
            turn.partial_response.clear();
        }
        if let Some(partial_response) = delta.turn_patch.partial_response {
            turn.partial_response = partial_response;
        }
        if let Some(append) = delta.turn_patch.partial_response_append {
            turn.partial_response.push_str(&append);
        }
        if delta.turn_patch.clear_pending_async_tool {
            turn.pending_async_tool = None;
        }
        if let Some(pending) = delta.turn_patch.pending_async_tool {
            turn.pending_async_tool = Some(pending);
        }
        if let Some(steps) = delta.turn_patch.steps {
            turn.steps = steps;
        }
        if !delta.turn_patch.steps_append.is_empty() {
            turn.steps.extend(delta.turn_patch.steps_append);
        }
        for patch in delta.turn_patch.event_view_patches {
            let Some(existing) = turn
                .event_views
                .iter_mut()
                .find(|entry| entry.id == patch.view.id)
            else {
                turn.event_views.push(patch.view);
                continue;
            };
            match patch.merge {
                AgentEventViewMergeStrategy::Replace => {
                    *existing = patch.view;
                }
                AgentEventViewMergeStrategy::AppendContent => {
                    if !patch.view.content.is_empty() {
                        existing.content.push_str(&patch.view.content);
                    }
                    if !patch.view.status.is_empty() {
                        existing.status = patch.view.status;
                    }
                    if !patch.view.title.is_empty() {
                        existing.title = patch.view.title;
                    }
                    if !patch.view.metadata.is_null() {
                        existing.metadata = patch.view.metadata;
                    }
                }
                AgentEventViewMergeStrategy::Update => {
                    if !patch.view.status.is_empty() {
                        existing.status = patch.view.status;
                    }
                    if !patch.view.title.is_empty() {
                        existing.title = patch.view.title;
                    }
                    if !patch.view.content.is_empty() {
                        existing.content = patch.view.content;
                    }
                    if !patch.view.metadata.is_null() {
                        existing.metadata = patch.view.metadata;
                    }
                }
            }
        }
        if let Some(usage) = delta.turn_patch.usage {
            turn.usage = Some(usage);
        }
        if let Some(error_code) = delta.turn_patch.error_code {
            turn.error_code = Some(error_code);
        }
        self.has_running_turn = self.turns.iter().any(|turn| {
            matches!(
                turn.status.as_str(),
                "queued" | "running" | "waiting_async_tool"
            )
        });
        for message in delta.message_appends {
            if !self
                .messages
                .iter()
                .any(|existing| existing.id == message.id)
            {
                self.messages.push(message);
            }
        }
        true
    }
}

#[derive(Clone, Deserialize)]
pub struct Scope {
    pub scope: String,
    pub path: String,
    pub content: String,
    pub editable: bool,
}

#[derive(Deserialize)]
pub struct Settings {
    pub effective: EffectiveSettings,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveSettings {
    pub default_harness_id: String,
    pub harnesses: Vec<Harness>,
}

#[derive(Deserialize)]
pub struct Harness {
    pub id: String,
    pub name: String,
    pub enabled: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Interaction {
    pub request_id: String,
    pub session_id: u64,
    pub title: String,
    pub tool_name: Option<String>,
    pub raw_input: Option<serde_json::Value>,
    pub options: Vec<InteractionOption>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InteractionOption {
    pub option_id: String,
    pub name: String,
}

#[derive(Deserialize)]
pub struct Plugins {
    pub installed: Vec<Plugin>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plugin {
    pub identifier: String,
    pub name: String,
    pub enabled: bool,
    pub built_in: bool,
    pub entry: Option<String>,
    pub contributes: PluginContributions,
}

#[derive(Default, Deserialize)]
pub struct PluginContributions {
    #[serde(default)]
    pub views: Vec<PluginView>,
    #[serde(default)]
    pub tools: Vec<Value>,
    #[serde(default)]
    pub skills: Vec<Value>,
    #[serde(default)]
    pub prompts: Vec<Value>,
}

#[derive(Deserialize)]
pub struct PluginView {
    pub id: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn snapshot(revision: u64, text: &str) -> SessionSnapshot {
        serde_json::from_value(json!({
            "revision": revision,
            "session": {
                "id": 1, "title": "Chat", "messages": [], "hasRunningTurn": true,
                "turns": [{"id": 2, "status": "running", "partialResponse": text}]
            }
        }))
        .unwrap()
    }

    fn delta(previous: u64, revision: u64, turn_id: u64, append: &str) -> TurnDelta {
        serde_json::from_value(json!({
            "revision": revision, "previousSessionRevision": previous,
            "sessionId": 1, "turnId": turn_id, "messageAppends": [],
            "turnPatch": {"partialResponseAppend": append, "acpSessionStart": "resumed"}
        }))
        .unwrap()
    }

    #[test]
    fn skips_other_session_revisions_and_recovers_missing_own_updates() {
        let mut current = Some(snapshot(4, "a"));
        let active = current.as_mut().unwrap();
        assert!(matches!(
            active.apply(delta(3, 8, 2, "b")),
            DeltaOutcome::Applied
        ));
        assert!(matches!(
            active.apply(delta(3, 8, 2, "b")),
            DeltaOutcome::Ignored
        ));
        assert!(matches!(
            active.apply(delta(10, 13, 2, "d")),
            DeltaOutcome::NeedsSnapshot
        ));
        assert!(matches!(
            active.apply(delta(8, 9, 9, "?")),
            DeltaOutcome::NeedsSnapshot
        ));
        assert_eq!(active.revision, 8);
        assert_eq!(active.session.turns[0].partial_response, "ab");
        assert!(matches!(
            active.session.turns[0].acp_session_start,
            Some(AcpSessionStart::Resumed)
        ));

        assert!(!accept_snapshot(&mut current, snapshot(4, "old")));
        assert!(!accept_snapshot(&mut current, snapshot(8, "duplicate")));
        assert!(accept_snapshot(&mut current, snapshot(13, "abcd")));
        let active = current.as_mut().unwrap();
        assert!(matches!(
            active.apply(delta(13, 20, 2, "e")),
            DeltaOutcome::Applied
        ));
        assert_eq!(active.session.turns[0].partial_response, "abcde");
    }

    #[test]
    fn applies_telemetry_steps_event_views_and_usage_deltas() {
        let mut snap = snapshot(1, "");
        let rich_delta: TurnDelta = serde_json::from_value(json!({
            "revision": 2,
            "previousSessionRevision": 1,
            "sessionId": 1,
            "turnId": 2,
            "messageAppends": [],
            "turnPatch": {
                "stepsAppend": [{
                    "ply": 1,
                    "selectedAction": "workspace.read",
                    "selectedKind": "tool",
                    "rationale": "read config",
                    "toolName": "workspace.read",
                    "toolInput": "{\"path\":\"test-config.toml\"}"
                }],
                "eventViewPatches": [{
                    "merge": "replace",
                    "view": {
                        "id": "ev-1",
                        "kind": "tool_call",
                        "status": "in_progress",
                        "title": "检查测试配置",
                        "content": "{\"path\":\"test-config.toml\"}",
                        "toolName": "workspace.read"
                    }
                }],
                "usage": {
                    "inputTokens": 420,
                    "outputTokens": 120,
                    "totalTokens": 540
                }
            }
        }))
        .unwrap();
        assert!(matches!(snap.apply(rich_delta), DeltaOutcome::Applied));
        let turn = &snap.session.turns[0];
        assert_eq!(turn.steps.len(), 1);
        assert_eq!(turn.event_views.len(), 1);
        assert_eq!(turn.event_views[0].title, "检查测试配置");
        assert_eq!(turn.usage.unwrap().total_tokens, 540);
    }
}
