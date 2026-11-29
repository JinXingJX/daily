use super::events::AgentEvent;
use super::types::{
    AgentEventView, AgentEventViewKind, AgentEventViewMergeStrategy, AgentEventViewPatch,
    AgentEventViewStatus, MessageRole,
};
use crate::state::AppState;
use serde_json::{json, Value};

pub fn apply_event_view_parsers(
    state: &mut AppState,
    event: &AgentEvent,
) -> Vec<AgentEventViewPatch> {
    let Some((session_id, turn_id)) = event_session_turn(event) else {
        return Vec::new();
    };
    let patches = default_event_view_patches(event);
    for patch in patches.iter().cloned() {
        state.apply_event_view_patch(session_id, turn_id, patch);
    }
    patches
}

fn event_session_turn(event: &AgentEvent) -> Option<(u64, u64)> {
    match event {
        AgentEvent::SettingsApplied { .. } | AgentEvent::AcpSessionOpened { .. } => None,
        AgentEvent::TurnStarted {
            session_id,
            turn_id,
        }
        | AgentEvent::ModelRequestStarted {
            session_id,
            turn_id,
            ..
        }
        | AgentEvent::ModelStreamChunk {
            session_id,
            turn_id,
            ..
        }
        | AgentEvent::ModelResponseReceived {
            session_id,
            turn_id,
            ..
        }
        | AgentEvent::ToolSelected {
            session_id,
            turn_id,
            ..
        }
        | AgentEvent::ToolResultProduced {
            session_id,
            turn_id,
            ..
        }
        | AgentEvent::AsyncToolPending {
            session_id,
            turn_id,
            ..
        }
        | AgentEvent::FinalSelected {
            session_id,
            turn_id,
            ..
        }
        | AgentEvent::TurnCompleted {
            session_id,
            turn_id,
            ..
        }
        | AgentEvent::TurnFailed {
            session_id,
            turn_id,
            ..
        } => Some((*session_id, *turn_id)),
    }
}

fn default_event_view_patches(event: &AgentEvent) -> Vec<AgentEventViewPatch> {
    let mut patches = match event {
        AgentEvent::TurnStarted { turn_id, .. } => vec![AgentEventViewPatch::new(
            runtime_view(
                format!("turn-{turn_id}-runtime-start"),
                "Run started",
                "Agent received the request and started.",
                AgentEventViewStatus::InProgress,
                None,
                Value::Null,
            ),
            AgentEventViewMergeStrategy::Update,
        )],
        AgentEvent::ModelRequestStarted {
            turn_id,
            ply,
            provider_kind,
            model,
            ..
        } => vec![AgentEventViewPatch::new(
            AgentEventView::new(
                format!("turn-{turn_id}-ply-{ply}-thought"),
                AgentEventViewKind::LlmThought,
                AgentEventViewStatus::InProgress,
                "Agent thinking",
                format!("Requesting {} / {}.", provider_kind.label(), model),
            )
            .with_ply(*ply)
            .with_metadata(json!({
                "providerKind": provider_kind,
                "model": model,
            })),
            AgentEventViewMergeStrategy::Update,
        )],
        AgentEvent::ModelStreamChunk {
            turn_id, ply, text, ..
        } => vec![AgentEventViewPatch::new(
            AgentEventView::new(
                format!("turn-{turn_id}-ply-{ply}-thought"),
                AgentEventViewKind::LlmThought,
                AgentEventViewStatus::InProgress,
                "Agent thinking",
                text,
            )
            .with_ply(*ply),
            AgentEventViewMergeStrategy::AppendContent,
        )],
        AgentEvent::ModelResponseReceived {
            turn_id,
            ply,
            raw_output,
            ..
        } => vec![AgentEventViewPatch::new(
            AgentEventView::new(
                format!("turn-{turn_id}-ply-{ply}-thought"),
                AgentEventViewKind::LlmThought,
                AgentEventViewStatus::Completed,
                "Agent thinking",
                "",
            )
            .with_ply(*ply)
            .with_metadata(json!({
                "rawOutput": raw_output,
            })),
            AgentEventViewMergeStrategy::Update,
        )],
        AgentEvent::ToolSelected {
            turn_id,
            ply,
            rationale,
            raw_output,
            tool_id,
            tool_name,
            tool_input,
            ..
        } => vec![AgentEventViewPatch::new(
            AgentEventView::new(
                tool_call_view_id(*turn_id, *ply, tool_id),
                AgentEventViewKind::ToolCall,
                AgentEventViewStatus::InProgress,
                format!("Tool call: {tool_name}"),
                tool_input,
            )
            .with_ply(*ply)
            .with_tool(tool_id, tool_name)
            .with_metadata(json!({
                "rationale": rationale,
                "rawOutput": raw_output,
            })),
            AgentEventViewMergeStrategy::Replace,
        )],
        AgentEvent::ToolResultProduced {
            turn_id,
            ply,
            tool_id,
            tool_name,
            observation,
            ..
        } => vec![
            AgentEventViewPatch::new(
                AgentEventView::new(
                    tool_call_view_id(*turn_id, *ply, tool_id),
                    AgentEventViewKind::ToolCall,
                    AgentEventViewStatus::Completed,
                    format!("Tool done: {tool_name}"),
                    "",
                )
                .with_ply(*ply)
                .with_tool(tool_id, tool_name),
                AgentEventViewMergeStrategy::Update,
            ),
            AgentEventViewPatch::new(
                AgentEventView::new(
                    format!("turn-{turn_id}-ply-{ply}-tool-{tool_id}-result"),
                    AgentEventViewKind::ToolResult,
                    AgentEventViewStatus::Completed,
                    format!("Tool result: {tool_name}"),
                    observation,
                )
                .with_ply(*ply)
                .with_tool(tool_id, tool_name),
                AgentEventViewMergeStrategy::Replace,
            ),
        ],
        AgentEvent::AsyncToolPending {
            turn_id,
            ply,
            tool_id,
            tool_name,
            rationale,
            input,
            pending_message,
            metadata,
            ..
        } => vec![AgentEventViewPatch::new(
            AgentEventView::new(
                tool_call_view_id(*turn_id, *ply, tool_id),
                AgentEventViewKind::ToolCall,
                AgentEventViewStatus::Waiting,
                format!("Waiting for tool: {tool_name}"),
                pending_message,
            )
            .with_ply(*ply)
            .with_tool(tool_id, tool_name)
            .with_metadata(json!({
                "rationale": rationale,
                "input": input,
                "metadata": metadata,
            })),
            AgentEventViewMergeStrategy::Update,
        )],
        AgentEvent::FinalSelected {
            turn_id,
            ply,
            rationale,
            raw_output,
            response,
            ..
        } => vec![AgentEventViewPatch::new(
            AgentEventView::new(
                format!("turn-{turn_id}-final"),
                AgentEventViewKind::AssistantText,
                AgentEventViewStatus::Completed,
                "Final reply",
                response,
            )
            .with_role(MessageRole::Assistant)
            .with_ply(*ply)
            .with_metadata(json!({
                "rationale": rationale,
                "rawOutput": raw_output,
            })),
            AgentEventViewMergeStrategy::Replace,
        )],
        AgentEvent::TurnCompleted {
            turn_id, strategy, ..
        } => vec![AgentEventViewPatch::new(
            runtime_view(
                format!("turn-{turn_id}-runtime-complete"),
                "Run completed",
                strategy,
                AgentEventViewStatus::Completed,
                None,
                Value::Null,
            ),
            AgentEventViewMergeStrategy::Replace,
        )],
        AgentEvent::TurnFailed {
            turn_id,
            error,
            raw_output,
            ..
        } => vec![AgentEventViewPatch::new(
            AgentEventView::new(
                format!("turn-{turn_id}-error"),
                AgentEventViewKind::Error,
                AgentEventViewStatus::Failed,
                "Run failed",
                error,
            )
            .with_metadata(json!({
                "rawOutput": raw_output,
            })),
            AgentEventViewMergeStrategy::Replace,
        )],
        AgentEvent::SettingsApplied { .. } | AgentEvent::AcpSessionOpened { .. } => Vec::new(),
    };
    for patch in &mut patches {
        patch.view.parser_id = "builtin.default".into();
    }
    patches
}

fn runtime_view(
    id: String,
    title: impl Into<String>,
    content: impl Into<String>,
    status: AgentEventViewStatus,
    ply: Option<usize>,
    metadata: Value,
) -> AgentEventView {
    let mut view = AgentEventView::new(id, AgentEventViewKind::Runtime, status, title, content)
        .with_metadata(metadata);
    view.ply = ply;
    view
}

fn tool_call_view_id(turn_id: u64, ply: usize, tool_id: &str) -> String {
    format!("turn-{turn_id}-ply-{ply}-tool-{tool_id}-call")
}
