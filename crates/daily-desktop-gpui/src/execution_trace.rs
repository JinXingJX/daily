//! Native Agent-CLI execution path model and flat typographic tree renderer.
//!
//! Renders every turn's real execution flow (thinking -> tool calls -> paired outputs ->
//! inline approvals -> checkpoint recovery -> final response) as a crisp vertical CLI tree
//! inspired by Claude Code and Codex CLI, with zero animations and zero visual bloat.

use crate::theme::MONO;
use crate::ui;
use crate::workspace::Turn;
use gpui::{div, prelude::*, px, rgb, Div, SharedString};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceKind {
    Thought,
    Tool,
    Approval,
    Error,
    Runtime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceStatus {
    Running,
    Waiting,
    Completed,
    Failed,
}

#[derive(Clone, Debug)]
pub struct TraceStep {
    pub key: String,
    pub kind: TraceKind,
    pub status: TraceStatus,
    /// Concise CLI verb (`Read`, `Search`, `Bash`, `Edit`, `Board.read`, `思考`).
    pub verb: String,
    /// Inline target summary (file path, query, command, or brief reasoning line).
    pub target: String,
    /// Optional raw tool input shown when expanded.
    pub input_detail: Option<String>,
    /// Optional tool output / observation / error shown when expanded.
    pub output_detail: Option<String>,
    /// Workspace file path if clickable to open in File view.
    pub file_path: Option<String>,
}

struct ToolIndexEntry {
    tool_id: Option<String>,
    ply: Option<usize>,
    tool_name: Option<String>,
    step_idx: usize,
}

/// Converts a backend `Turn` into a clean, deduplicated chronological CLI execution path.
pub fn build_trace_steps(turn: &Turn) -> Vec<TraceStep> {
    let mut steps: Vec<TraceStep> = Vec::new();
    let mut tool_index: Vec<ToolIndexEntry> = Vec::new();

    for ev in &turn.event_views {
        match ev.kind.as_str() {
            "user_input" | "assistant_text" => continue,
            "llm_thought" => {
                let text = ev.content.trim();
                let raw_out = ev
                    .metadata
                    .get("rawOutput")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let body = if !text.is_empty() {
                    text.to_owned()
                } else if let Some(raw) = raw_out {
                    raw.to_owned()
                } else {
                    continue;
                };
                let summary = first_line_preview(&body, 78);
                steps.push(TraceStep {
                    key: format!("t{}:{}", turn.id, ev.id),
                    kind: TraceKind::Thought,
                    status: parse_status(&ev.status),
                    verb: "思考".into(),
                    target: summary,
                    input_detail: None,
                    output_detail: Some(body),
                    file_path: None,
                });
            }
            "tool_call" => {
                let raw_name = ev.tool_name.as_deref().unwrap_or(ev.title.as_str());
                let verb = cli_verb(raw_name);
                let (target, file_path) =
                    summarize_tool_input(&ev.content, &ev.metadata, &ev.title);
                let input_detail =
                    (!ev.content.trim().is_empty()).then(|| pretty_json_or_raw(&ev.content));
                let idx = steps.len();
                steps.push(TraceStep {
                    key: format!("t{}:{}", turn.id, ev.id),
                    kind: if ev.status == "waiting" {
                        TraceKind::Approval
                    } else {
                        TraceKind::Tool
                    },
                    status: parse_status(&ev.status),
                    verb,
                    target,
                    input_detail,
                    output_detail: None,
                    file_path,
                });
                tool_index.push(ToolIndexEntry {
                    tool_id: ev.tool_id.clone(),
                    ply: ev.ply,
                    tool_name: ev.tool_name.clone(),
                    step_idx: idx,
                });
            }
            "tool_result" => {
                let matched = tool_index.iter().rev().find_map(|entry| {
                    let id_hit = ev.tool_id.is_some() && ev.tool_id == entry.tool_id;
                    let name_hit = ev.tool_name.is_some()
                        && ev.tool_name == entry.tool_name
                        && (ev.ply.is_none() || ev.ply == entry.ply);
                    (id_hit || name_hit).then_some(entry.step_idx)
                });
                let obs = (!ev.content.trim().is_empty()).then(|| ev.content.trim().to_owned());
                if let Some(idx) = matched {
                    steps[idx].output_detail = obs;
                    if steps[idx].status == TraceStatus::Running {
                        steps[idx].status = parse_status(&ev.status);
                    }
                } else {
                    let verb = cli_verb(ev.tool_name.as_deref().unwrap_or(&ev.title));
                    steps.push(TraceStep {
                        key: format!("t{}:{}", turn.id, ev.id),
                        kind: TraceKind::Tool,
                        status: parse_status(&ev.status),
                        verb,
                        target: first_line_preview(&ev.title, 64),
                        input_detail: None,
                        output_detail: obs,
                        file_path: None,
                    });
                }
            }
            "error" => {
                steps.push(TraceStep {
                    key: format!("t{}:{}", turn.id, ev.id),
                    kind: TraceKind::Error,
                    status: TraceStatus::Failed,
                    verb: "错误".into(),
                    target: first_line_preview(
                        if ev.content.trim().is_empty() {
                            &ev.title
                        } else {
                            &ev.content
                        },
                        84,
                    ),
                    input_detail: None,
                    output_detail: (!ev.content.trim().is_empty()).then(|| ev.content.clone()),
                    file_path: None,
                });
            }
            "runtime" => {
                // Skip noisy boilerplate "Run started" if real steps already exist.
                if ev.id.ends_with("runtime-start") {
                    continue;
                }
                if !ev.title.trim().is_empty() {
                    steps.push(TraceStep {
                        key: format!("t{}:{}", turn.id, ev.id),
                        kind: TraceKind::Runtime,
                        status: parse_status(&ev.status),
                        verb: "系统".into(),
                        target: first_line_preview(&ev.title, 72),
                        input_detail: None,
                        output_detail: (!ev.content.trim().is_empty()).then(|| ev.content.clone()),
                        file_path: None,
                    });
                }
            }
            _ => {}
        }
    }

    // Fallback to DecisionStep records when event_views are empty (older sessions or hooks).
    if steps.is_empty() {
        for (idx, step) in turn.steps.iter().enumerate() {
            if let Some(tool) = &step.tool_name {
                let raw_input = step.tool_input.as_deref().unwrap_or_default();
                let (target, file_path) = summarize_tool_input(raw_input, &Value::Null, tool);
                let status = if step.observation.is_some() {
                    TraceStatus::Completed
                } else if turn.status == "failed" {
                    TraceStatus::Failed
                } else {
                    TraceStatus::Running
                };
                steps.push(TraceStep {
                    key: format!("t{}:step-{}", turn.id, idx),
                    kind: TraceKind::Tool,
                    status,
                    verb: cli_verb(tool),
                    target,
                    input_detail: (!raw_input.trim().is_empty())
                        .then(|| pretty_json_or_raw(raw_input)),
                    output_detail: step.observation.clone(),
                    file_path,
                });
            } else if !step.rationale.trim().is_empty() {
                steps.push(TraceStep {
                    key: format!("t{}:rat-{}", turn.id, idx),
                    kind: TraceKind::Thought,
                    status: TraceStatus::Completed,
                    verb: if step.selected_action.is_empty() {
                        "思考".into()
                    } else {
                        cli_verb(&step.selected_action)
                    },
                    target: first_line_preview(&step.rationale, 78),
                    input_detail: None,
                    output_detail: Some(step.rationale.clone()),
                    file_path: None,
                });
            }
        }
    }

    // Surface pending async tool if not already listed as waiting.
    if let Some(pending) = &turn.pending_async_tool {
        let already = steps
            .iter()
            .any(|s| s.status == TraceStatus::Waiting && s.verb == cli_verb(&pending.tool_name));
        if !already {
            let input_str = serde_json::to_string_pretty(&pending.input).unwrap_or_default();
            let (target, file_path) =
                summarize_tool_input(&input_str, &Value::Null, &pending.tool_name);
            steps.push(TraceStep {
                key: format!("t{}:pending-{}", turn.id, pending.tool_id),
                kind: TraceKind::Approval,
                status: TraceStatus::Waiting,
                verb: cli_verb(&pending.tool_name),
                target,
                input_detail: (!input_str.is_empty()).then_some(input_str),
                output_detail: (!pending.pending_message.is_empty())
                    .then(|| pending.pending_message.clone())
                    .or_else(|| (!pending.rationale.is_empty()).then(|| pending.rationale.clone())),
                file_path,
            });
        }
    }

    steps
}

/// Returns the most recent workspace file path currently being read/edited in a running turn.
pub fn active_watched_file(turn: Option<&Turn>) -> Option<String> {
    let turn = turn?;
    if !matches!(turn.status.as_str(), "running" | "waiting_async_tool") {
        return None;
    }
    build_trace_steps(turn)
        .into_iter()
        .rev()
        .find(|s| matches!(s.status, TraceStatus::Running | TraceStatus::Waiting))
        .and_then(|s| s.file_path)
}

/// Renders a formatted monospace code/diff detail block inside an expanded CLI branch.
pub fn render_detail_block(text: &str) -> Div {
    let t = ui::t();
    let mut block = div()
        .px(px(10.))
        .py(px(6.))
        .rounded(px(4.))
        .bg(rgb(t.well))
        .border_1()
        .border_color(rgb(t.line_shell))
        .font_family(MONO)
        .text_size(px(11.))
        .line_height(px(17.))
        .flex()
        .flex_col();

    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len();
    for line in lines.into_iter().take(28) {
        let (row_bg, fg) = if line.starts_with('+') && !line.starts_with("+++") {
            (Some(rgb(t.tint_verdigris)), rgb(t.datum_verdigris))
        } else if line.starts_with('-') && !line.starts_with("---") {
            (Some(rgb(t.tint_rose)), rgb(t.ghost_rose))
        } else if line.starts_with("@@") {
            (Some(rgb(t.tint_loom)), rgb(t.loom_active))
        } else {
            (None, rgb(t.ink_2))
        };
        block = block.child(
            div()
                .px(px(4.))
                .rounded(px(2.))
                .when_some(row_bg, |row, bg| row.bg(bg))
                .text_color(fg)
                .child(line.to_owned()),
        );
    }
    if total > 28 {
        block = block.child(
            div()
                .pt(px(4.))
                .text_color(rgb(t.ink_3))
                .child(format!("… 共 {total} 行")),
        );
    }
    block
}

pub fn status_glyph(status: TraceStatus) -> (&'static str, u32) {
    let t = ui::t();
    match status {
        TraceStatus::Running => ("●", t.loom_active),
        TraceStatus::Waiting => ("◐", t.gate_cutaway),
        TraceStatus::Completed => ("✓", t.datum_verdigris),
        TraceStatus::Failed => ("✕", t.ghost_rose),
    }
}

pub fn turn_summary_meta(turn: &Turn, step_count: usize) -> SharedString {
    let mut parts = Vec::new();
    if step_count > 0 {
        parts.push(format!("{step_count} steps"));
    }
    if let Some(usage) = turn.usage {
        let total = if usage.total_tokens > 0 {
            usage.total_tokens
        } else {
            usage.input_tokens.saturating_add(usage.output_tokens)
        };
        if total > 0 {
            parts.push(format!("{total} tok"));
        }
    }
    if parts.is_empty() {
        match turn.status.as_str() {
            "running" => "运行中".into(),
            "queued" => "排队中".into(),
            "waiting_async_tool" => "等待授权".into(),
            "failed" => "已中断".into(),
            _ => "完成".into(),
        }
    } else {
        parts.join(" · ").into()
    }
}

fn parse_status(raw: &str) -> TraceStatus {
    match raw {
        "in_progress" | "running" => TraceStatus::Running,
        "waiting" => TraceStatus::Waiting,
        "failed" | "error" => TraceStatus::Failed,
        _ => TraceStatus::Completed,
    }
}

fn cli_verb(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_start_matches("Tool call:")
        .trim_start_matches("Tool done:")
        .trim_start_matches("Tool result:")
        .trim_start_matches("Waiting for tool:")
        .trim();
    match trimmed {
        "workspace.read" | "read_file" | "Read" => "Read".into(),
        "workspace.list" | "list_dir" | "List" => "List".into(),
        "workspace.search" | "grep" | "Search" => "Search".into(),
        "workspace.write" | "workspace.writeText" | "write_file" => "Write".into(),
        "edit_file" | "Edit" => "Edit".into(),
        "bash" | "shell" | "run_command" | "Bash" => "Bash".into(),
        "board.list" => "Board.list".into(),
        "board.read" => "Board.read".into(),
        "board.propose" => "Board.propose".into(),
        other if other.starts_with("subagent.") => {
            format!("Agent({})", other.trim_start_matches("subagent."))
        }
        "" => "Tool".into(),
        other => other.to_owned(),
    }
}

fn summarize_tool_input(
    content: &str,
    metadata: &Value,
    fallback_title: &str,
) -> (String, Option<String>) {
    let parsed = serde_json::from_str::<Value>(content)
        .ok()
        .or_else(|| metadata.get("input").cloned());
    if let Some(obj) = parsed.as_ref().and_then(Value::as_object) {
        for key in ["path", "file", "filePath", "relativePath", "target"] {
            if let Some(p) = obj.get(key).and_then(Value::as_str) {
                let p = p.trim();
                if !p.is_empty() {
                    let range = obj
                        .get("startLine")
                        .and_then(Value::as_u64)
                        .map(|s| format!(" (L{s})"))
                        .unwrap_or_default();
                    let is_path = p != "." && !p.starts_with("http");
                    return (format!("{p}{range}"), is_path.then(|| p.to_owned()));
                }
            }
        }
        for key in ["query", "command", "cmd", "boardId", "task", "url"] {
            if let Some(v) = obj.get(key).and_then(Value::as_str) {
                let v = v.trim();
                if !v.is_empty() {
                    return (first_line_preview(v, 68), None);
                }
            }
        }
    }
    let clean = content.trim();
    if !clean.is_empty() {
        (first_line_preview(clean, 68), None)
    } else {
        (first_line_preview(fallback_title, 68), None)
    }
}

fn pretty_json_or_raw(raw: &str) -> String {
    serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|v| serde_json::to_string_pretty(&v).ok())
        .unwrap_or_else(|| raw.trim().to_owned())
}

fn first_line_preview(text: &str, max_chars: usize) -> String {
    let first = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let count = first.chars().count();
    if count <= max_chars {
        first.to_owned()
    } else {
        let mut s: String = first.chars().take(max_chars).collect();
        s.push('…');
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::{AgentEventView, DecisionStep, ModelUsage};
    use serde_json::json;

    #[test]
    fn pairs_tool_calls_with_results_and_normalizes_cli_verbs() {
        let turn = Turn {
            id: 12,
            acp_session_start: None,
            prompt: "check config".into(),
            response: "done".into(),
            strategy: String::new(),
            status: "completed".into(),
            partial_response: String::new(),
            steps: Vec::new(),
            event_views: vec![
                AgentEventView {
                    id: "e1".into(),
                    kind: "llm_thought".into(),
                    status: "completed".into(),
                    title: "Agent thinking".into(),
                    content: "先读取配置文件".into(),
                    ply: Some(1),
                    tool_id: None,
                    tool_name: None,
                    metadata: Value::Null,
                },
                AgentEventView {
                    id: "e2".into(),
                    kind: "tool_call".into(),
                    status: "completed".into(),
                    title: "Tool done: workspace.read".into(),
                    content: r#"{"path":"test-config.toml","startLine":12}"#.into(),
                    ply: Some(1),
                    tool_id: Some("call-1".into()),
                    tool_name: Some("workspace.read".into()),
                    metadata: json!({}),
                },
                AgentEventView {
                    id: "e3".into(),
                    kind: "tool_result".into(),
                    status: "completed".into(),
                    title: "Tool result: workspace.read".into(),
                    content: "request_timeout_s = 10".into(),
                    ply: Some(1),
                    tool_id: Some("call-1".into()),
                    tool_name: Some("workspace.read".into()),
                    metadata: Value::Null,
                },
            ],
            agent_name: Some("Codex".into()),
            pending_async_tool: None,
            usage: Some(ModelUsage {
                input_tokens: 200,
                output_tokens: 80,
                total_tokens: 280,
            }),
            error_code: None,
        };

        let trace = build_trace_steps(&turn);
        assert_eq!(trace.len(), 2);
        assert_eq!(trace[0].kind, TraceKind::Thought);
        assert_eq!(trace[1].verb, "Read");
        assert_eq!(trace[1].target, "test-config.toml (L12)");
        assert_eq!(trace[1].file_path.as_deref(), Some("test-config.toml"));
        assert_eq!(
            trace[1].output_detail.as_deref(),
            Some("request_timeout_s = 10")
        );
    }

    #[test]
    fn falls_back_to_decision_steps_when_event_views_absent() {
        let turn = Turn {
            id: 5,
            acp_session_start: None,
            prompt: "search".into(),
            response: String::new(),
            strategy: String::new(),
            status: "running".into(),
            partial_response: String::new(),
            steps: vec![DecisionStep {
                selected_action: "workspace.search".into(),
                rationale: String::new(),
                tool_name: Some("workspace.search".into()),
                tool_input: Some(r#"{"query":"timeout"}"#.into()),
                observation: Some("test.log:420 timed out".into()),
            }],
            event_views: Vec::new(),
            agent_name: None,
            pending_async_tool: None,
            usage: None,
            error_code: None,
        };

        let trace = build_trace_steps(&turn);
        assert_eq!(trace.len(), 1);
        assert_eq!(trace[0].verb, "Search");
        assert_eq!(trace[0].target, "timeout");
        assert_eq!(trace[0].status, TraceStatus::Completed);
    }
}
