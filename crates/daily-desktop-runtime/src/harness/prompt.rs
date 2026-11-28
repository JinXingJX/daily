//! ACP prompt preamble assembly, response content extraction, and thought-level alias mapping.

use super::acp_harness::AcpTurnPlan;
use crate::agent::types::{DialogueMessage, MessageRole};
use serde_json::{json, Value};

pub(super) fn previous_dialogue(plan: &AcpTurnPlan) -> impl Iterator<Item = &DialogueMessage> {
    plan.dialogue.iter().rev().filter(|message| {
        message.turn_id != Some(plan.turn_id)
            && !(message.turn_id.is_none() && message.content == crate::state::INTRO_MESSAGE)
            && plan
                .history_summary
                .as_ref()
                .is_none_or(|summary| message.id > summary.through_message_id)
    })
}

pub(super) fn build_acp_prompt_text(
    plan: &AcpTurnPlan,
    is_new_session: bool,
    skills_bundle: Option<&crate::skills::ProjectedSkillsBundle>,
) -> String {
    let mut preamble = Vec::new();
    if is_new_session {
        preamble.push(format!(
            "Workspace directory: {}",
            plan.workspace_root.display()
        ));
        if !plan.system_prompt.trim().is_empty() {
            preamble.push(format!(
                "Agent instructions:\n{}",
                plan.system_prompt.trim()
            ));
        }
        if let Some(summary) = &plan.history_summary {
            preamble.push(format!(
                "Earlier conversation summary:\n{}",
                summary.content
            ));
        }
        let mut history: Vec<_> = previous_dialogue(plan)
            .take(12)
            .map(|message| {
                let role = match message.role {
                    MessageRole::User => "User",
                    MessageRole::Assistant => "Assistant",
                };
                format!(
                    "{role}: {}",
                    message.content.chars().take(2000).collect::<String>()
                )
            })
            .collect();
        if !history.is_empty() {
            history.reverse();
            preamble.push(format!("Recent conversation:\n{}", history.join("\n\n")));
        }
        if plan.harness.expose_mcp {
            preamble.push(
                "Daily plugins are exposed via the connected `daily` MCP server (tools prefixed with `daily__`). Prefer Daily MCP tools for workspace plugin operations (notes, journals, novels, timelines, dramas) and check `daily__get_context` when needed."
                    .into(),
            );
        }
        if let Some(bundle) = skills_bundle {
            if !bundle.skills.is_empty() {
                let names = bundle
                    .skills
                    .iter()
                    .take(20)
                    .map(|s| format!("- {} ({})", s.name, s.path))
                    .collect::<Vec<_>>()
                    .join("\n");
                preamble.push(format!(
                    "Projected Daily skills directory: {}\nAvailable Daily skills:\n{}",
                    bundle.root_dir.display(),
                    names
                ));
            }
        }
    }
    if let Some(target) = &plan.active_object {
        preamble.push(format!(
            "Current Daily plugin object for follow-ups: {}",
            json!(target)
        ));
    }
    if let Some(template) = &plan.requested_template {
        preamble.push(format!(
            "Requested prompt template ({}):\n{}",
            template["id"].as_str().unwrap_or(""),
            template["body"].as_str().unwrap_or_default()
        ));
    }

    if preamble.is_empty() {
        plan.prompt.clone()
    } else {
        format!(
            "<daily_workspace_context>\n{}\n</daily_workspace_context>\n\n{}",
            preamble.join("\n\n"),
            plan.prompt
        )
    }
}

pub(super) fn extract_content_text(content: Option<&Value>) -> Option<String> {
    let content = content?;
    if let Some(text) = content.get("text").and_then(Value::as_str) {
        return Some(text.to_string());
    }
    if let Some(arr) = content.as_array() {
        let mut out = String::new();
        for block in arr {
            if let Some(t) = block.get("text").and_then(Value::as_str) {
                out.push_str(t);
            }
        }
        if !out.is_empty() {
            return Some(out);
        }
    }
    None
}

pub(super) fn extract_tool_update_content(content: Option<&Value>) -> Option<String> {
    let arr = content?.as_array()?;
    let mut parts = Vec::new();
    for item in arr {
        if let Some(t) = item.pointer("/content/text").and_then(Value::as_str) {
            parts.push(t.to_string());
        } else if let Some(t) = item.get("text").and_then(Value::as_str) {
            parts.push(t.to_string());
        }
    }
    (!parts.is_empty()).then(|| parts.join("\n"))
}

pub(super) fn extract_prompt_result_text(result: &Value) -> Option<String> {
    if let Some(text) = result.get("text").and_then(Value::as_str) {
        return Some(text.to_string());
    }
    extract_content_text(result.get("content"))
}

pub(super) fn resolve_thought_level_for_server(requested: &str, available: &[String]) -> String {
    if available.is_empty() || available.iter().any(|item| item == requested) {
        return requested.to_string();
    }
    let normalized = requested.trim().to_ascii_lowercase();
    let aliases: &[&str] = match normalized.as_str() {
        "extra_high" | "extra-high" | "xhigh" | "max" => {
            &["extra_high", "extra-high", "xhigh", "max", "ultra", "high"]
        }
        "high" => &["high", "medium"],
        "medium" => &["medium", "med", "default"],
        "low" => &["low", "minimal", "min"],
        _ => &[],
    };
    for alias in aliases {
        if let Some(found) = available
            .iter()
            .find(|item| item.eq_ignore_ascii_case(alias))
        {
            return found.clone();
        }
    }
    requested.to_string()
}
