//! ACP permission request bridging and Daily MCP auto-approval policy.

use super::acp_client::{AcpClient, AcpIncomingRequest};
use super::acp_harness::{AcpMcpBridge, AcpTurnPlan};
use super::quirks::declared_daily_mcp_tool;
use super::{HarnessInteractionEvent, HarnessInteractionOption, HarnessPermissionMode};
use crate::runtime::context::RuntimeContext;
use serde_json::{json, Value};

pub(super) fn cancelled_permission() -> Value {
    json!({"outcome": {"outcome": "cancelled"}})
}

pub(super) fn handle_permission_request(
    app: &RuntimeContext,
    plan: &AcpTurnPlan,
    client: &AcpClient,
    bridge: &AcpMcpBridge,
    req: AcpIncomingRequest,
) {
    let tool_call = req
        .params
        .get("toolCall")
        .or_else(|| req.params.pointer("/subject/toolCall"))
        .unwrap_or(&Value::Null);
    let title = req
        .params
        .get("title")
        .or_else(|| tool_call.get("title"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Tool permission request")
        .to_string();
    let kind = tool_call
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let raw_input = tool_call
        .get("rawInput")
        .or_else(|| req.params.get("subject"))
        .cloned();

    let options: Vec<HarnessInteractionOption> = req
        .params
        .get("options")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|opt| {
                    let option_id = opt.get("optionId").and_then(Value::as_str)?.to_string();
                    let name = opt
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(&option_id)
                        .to_string();
                    let kind = opt
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    Some(HarnessInteractionOption {
                        option_id,
                        name,
                        kind,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let is_daily_mcp_tool = bridge.registration.as_ref().is_some_and(|registration| {
        let raw = &tool_call["rawInput"];
        let declared_name = declared_daily_mcp_tool(plan.harness.kind, tool_call);
        !matches!(kind.as_str(), "execute" | "terminal" | "command")
            && raw["CommandLine"].is_null()
            && req.params["subject"]["type"] != "command"
            && declared_name.is_some_and(|name| {
                crate::mcp::build_tool_list(app, &registration.scope)
                    .iter()
                    .any(|tool| tool["name"] == name)
            })
    });

    let auto_approve = is_daily_mcp_tool
        || matches!(
            plan.permission_mode,
            HarnessPermissionMode::Auto | HarnessPermissionMode::FullAccess
        )
        || (plan.permission_mode == HarnessPermissionMode::AutoAcceptEdits
            && matches!(kind.as_str(), "edit" | "write" | "read" | "search"));

    if auto_approve {
        if let Some(allow) = options.iter().find(|opt| opt.kind == "allow_once") {
            let _ = client.send_response(
                req.id,
                json!({
                    "outcome": {
                        "outcome": "selected",
                        "optionId": allow.option_id
                    }
                }),
            );
            return;
        }
    }

    // Supervised mode: surface permission prompt in Daily chat UI via `harness://interaction`.
    let Ok((event_payload, rx)) =
        app.store
            .harnesses
            .register_interaction(HarnessInteractionEvent {
                request_id: String::new(),
                session_id: plan.session_id,
                turn_id: plan.turn_id,
                harness_id: plan.harness.id.clone(),
                title,
                tool_name: (!kind.is_empty()).then_some(kind),
                raw_input,
                options,
                resolved: false,
            })
    else {
        let _ = client.send_response(req.id, cancelled_permission());
        return;
    };

    crate::runtime::events::emit_interaction(app, event_payload);

    let client = client.clone();
    let req_id = req.id;
    tokio::spawn(async move {
        let decision = rx.await.ok().flatten();
        let outcome = match decision {
            Some(option_id) => json!({
                "outcome": {
                    "outcome": "selected",
                    "optionId": option_id
                }
            }),
            None => cancelled_permission(),
        };
        let _ = client.send_response(req_id, outcome);
    });
}
