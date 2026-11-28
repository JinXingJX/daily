//! MCP tool catalog & execution dispatch, sharing canonical built-in tool specs with `agent::composition`.

use super::{DeferredCall, McpTurnScope};
use crate::agent::composition::{
    get_skill_schema, list_skills_schema, DAILY_ASK_USER_DESCRIPTION, DAILY_ASK_USER_TOOL_NAME,
    DAILY_GET_SKILL_DESCRIPTION, DAILY_GET_SKILL_TOOL_NAME, DAILY_LIST_SKILLS_DESCRIPTION,
    DAILY_LIST_SKILLS_TOOL_NAME,
};
use crate::capabilities::{self, CapabilityDispatch};
use crate::plugins::PluginToolEffect;
use crate::runtime::context::RuntimeContext;
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use tokio::sync::watch;

pub(crate) fn build_tool_list(app: &RuntimeContext, scope: &McpTurnScope) -> Vec<Value> {
    let mut tools = vec![
        json!({
            "name": "daily__get_context",
            "title": "Get Daily Workspace Context",
            "description": "Returns the active Daily session, workspace directory, focused plugin object, enabled plugins, and generated skills location.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
            "annotations": { "title": "Get Daily Workspace Context", "readOnlyHint": true, "destructiveHint": false }
        }),
        json!({
            "name": "daily__get_task_status",
            "title": "Get Daily Task Status",
            "description": "Inspects the current status, progress, artifact, or result of a queued Daily plugin workflow or worker task.",
            "inputSchema": {
                "type": "object",
                "properties": { "taskId": { "type": "string", "description": "Task identifier returned by a workflow or worker call." } },
                "required": ["taskId"],
                "additionalProperties": false
            },
            "annotations": { "title": "Get Daily Task Status", "readOnlyHint": true, "destructiveHint": false }
        }),
        json!({
            "name": "daily__search_prompts",
            "title": "Search Daily Prompt Templates",
            "description": "Search Daily plugin and personal domain prompt templates by keyword.",
            "inputSchema": {
                "type": "object",
                "properties": { "query": { "type": "string", "description": "Optional search keyword." } },
                "additionalProperties": false
            },
            "annotations": { "title": "Search Daily Prompt Templates", "readOnlyHint": true, "destructiveHint": false }
        }),
        json!({
            "name": "daily__get_prompt",
            "title": "Get Daily Prompt Template",
            "description": "Read the full instructions of a specific Daily prompt template by ID.",
            "inputSchema": {
                "type": "object",
                "properties": { "id": { "type": "string", "description": "Prompt template ID from daily__search_prompts." } },
                "required": ["id"],
                "additionalProperties": false
            },
            "annotations": { "title": "Get Daily Prompt Template", "readOnlyHint": true, "destructiveHint": false }
        }),
        json!({
            "name": "daily__list_workers",
            "title": "List Daily Workers",
            "description": "Lists configured Daily sub-agents and legacy plugin workers that can be invoked in the background.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
            "annotations": { "title": "List Daily Workers", "readOnlyHint": true, "destructiveHint": false }
        }),
        json!({
            "name": "daily__invoke_worker",
            "title": "Invoke Daily Worker",
            "description": "Queues a background Daily worker task using owner, role, optional scope, and message.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "owner": { "type": "string" },
                    "role": { "type": "string" },
                    "scope": { "type": "string" },
                    "message": { "type": "string" }
                },
                "required": ["owner", "role", "message"],
                "additionalProperties": false
            },
            "annotations": { "title": "Invoke Daily Worker", "readOnlyHint": false, "destructiveHint": false }
        }),
    ];

    if scope.router || scope.worker {
        tools.retain(|tool| {
            !matches!(
                tool["name"].as_str(),
                Some(
                    "daily__list_workers"
                        | "daily__invoke_worker"
                        | "daily__search_prompts"
                        | "daily__get_prompt"
                )
            )
        });
    } else if scope.require_approval_for_writes {
        tools.retain(|tool| tool["name"] != "daily__invoke_worker");
    }
    if scope.router {
        tools.extend(
            crate::workers::tool_definitions()
                .into_iter()
                .map(|(id, description, schema)| {
                    json!({"name":format!("daily__{id}"),"description":description,"inputSchema":schema})
                }),
        );
    }
    if scope.worker {
        tools.push(json!({
            "name": DAILY_ASK_USER_TOOL_NAME,
            "description": DAILY_ASK_USER_DESCRIPTION,
            "inputSchema": crate::workers::question_schema(),
        }));
    }
    if !scope.allowed_plugin_ids.is_empty() {
        tools.extend([
            json!({
                "name": DAILY_LIST_SKILLS_TOOL_NAME,
                "description": DAILY_LIST_SKILLS_DESCRIPTION,
                "inputSchema": list_skills_schema(),
            }),
            json!({
                "name": DAILY_GET_SKILL_TOOL_NAME,
                "description": DAILY_GET_SKILL_DESCRIPTION,
                "inputSchema": get_skill_schema(),
            }),
        ]);
    }
    for spec in capabilities::list_plugin_tools(
        &app.store,
        &scope.allowed_plugin_ids,
        scope.expected_object(),
    ) {
        let effect_label = match spec.tool.effect {
            PluginToolEffect::Read => "read",
            PluginToolEffect::Write => "write",
            PluginToolEffect::Proposal => "proposal",
            PluginToolEffect::Workflow => "workflow",
        };
        tools.push(json!({
            "name": spec.mcp_name,
            "title": spec.tool.title,
            "description": format!("[{}] {} (effect: {})", spec.plugin_name, spec.tool.description, effect_label),
            "inputSchema": spec.tool.input_schema,
            "annotations": {
                "title": spec.tool.title,
                "readOnlyHint": spec.tool.effect == PluginToolEffect::Read,
                "destructiveHint": spec.tool.effect == PluginToolEffect::Write
            }
        }));
    }

    tools
}

pub(super) async fn execute_tool_call(
    app: &RuntimeContext,
    scope: &McpTurnScope,
    params: &Value,
    cancelled: watch::Receiver<bool>,
) -> Result<Value, (i64, String)> {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return Err((-32602, "tools/call requires a tool name.".into()));
    };
    let arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    if *cancelled.borrow() {
        return Ok(mcp_tool_err("Tool call cancelled."));
    }
    if !scope.prompt_started.load(Ordering::Acquire)
        || *scope.closed.borrow()
        || !capabilities::is_turn_running(&app.store, scope.session_id, scope.turn_id)
    {
        return Ok(mcp_tool_err("This MCP turn has ended."));
    }
    if (scope.router || scope.worker)
        && !build_tool_list(app, scope)
            .iter()
            .any(|tool| tool["name"] == name)
    {
        return Ok(mcp_tool_err("Tool is unavailable to this agent."));
    }
    if scope.router {
        if let Some(id) = name.strip_prefix("daily__").filter(|id| {
            crate::workers::tool_definitions()
                .iter()
                .any(|(known, _, _)| known == id)
        }) {
            return Ok(
                match scope.admit(|| {
                    crate::workers::call_tool(app, scope.session_id, scope.turn_id, id, arguments)
                }) {
                    Some(Ok(value)) => mcp_tool_ok(&value),
                    Some(Err(error)) => mcp_tool_err(&error),
                    None => mcp_tool_err("This MCP turn has ended."),
                },
            );
        }
    }
    match name {
        DAILY_ASK_USER_TOOL_NAME if scope.worker => {
            match scope.admit(|| {
                crate::workers::ask_user(
                    &app.store,
                    scope.session_id,
                    scope.turn_id,
                    &arguments,
                    None,
                )
            }) {
                Some(Ok((id, question))) => {
                    scope.deferred.send_if_modified(|slot| {
                        if slot.is_some() {
                            return false;
                        }
                        *slot = Some(DeferredCall {
                            id: id.clone(),
                            title: "Ask the user".into(),
                            tool_id: name.into(),
                            input: arguments,
                            message: question,
                        });
                        true
                    });
                    Ok(mcp_tool_ok(
                        &json!({"status":"waiting_input","questionId":id}),
                    ))
                }
                Some(Err(error)) => Ok(mcp_tool_err(&error)),
                None => Ok(mcp_tool_err("This MCP turn has ended.")),
            }
        }
        DAILY_LIST_SKILLS_TOOL_NAME | DAILY_GET_SKILL_TOOL_NAME => {
            let result = if name == DAILY_LIST_SKILLS_TOOL_NAME {
                crate::skills::catalog(&app.store, &scope.allowed_plugin_ids)
            } else {
                crate::skills::get(
                    &app.store,
                    &scope.allowed_plugin_ids,
                    arguments["id"].as_str().unwrap_or_default(),
                )
            };
            Ok(match result {
                Ok(value) => mcp_tool_ok(&value),
                Err(error) => mcp_tool_err(&error),
            })
        }
        "daily__get_context" => {
            let active_object = scope
                .active_object
                .as_ref()
                .filter(|object| scope.router || scope.allows_plugin(&object.plugin_id));
            let enabled_plugins = app
                .store
                .state
                .lock()
                .ok()
                .map(|state| {
                    state
                        .plugins
                        .installed_manifests()
                        .into_iter()
                        .filter(|p| p.enabled && scope.allows_plugin(&p.identifier))
                        .map(|p| {
                            json!({
                                "id": p.identifier,
                                "name": p.name,
                                "tools": p.contributes.tools().iter().map(|t| capabilities::mcp_tool_name(&p.identifier, &t.id)).collect::<Vec<_>>()
                            })
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let value = json!({
                "sessionId": scope.session_id,
                "turnId": scope.turn_id,
                "workspaceRoot": scope.workspace_root,
                "activeObject": active_object,
                "enabledPlugins": enabled_plugins,
            });
            Ok(mcp_tool_ok(&value))
        }
        "daily__get_task_status" => {
            let task_id = arguments
                .get("taskId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            match capabilities::get_task_status(
                &app.store,
                scope.session_id,
                &scope.allowed_plugin_ids,
                task_id,
            ) {
                Ok(value) => Ok(mcp_tool_ok(&value)),
                Err(error) => Ok(mcp_tool_err(&error)),
            }
        }
        "daily__search_prompts" => match crate::prompts::list(&app.store, arguments) {
            Ok(mut value) => {
                if let Some(prompts) = value.as_array_mut() {
                    prompts.retain(|prompt| {
                        prompt["pluginId"]
                            .as_str()
                            .is_none_or(|id| scope.allows_plugin(id))
                    });
                }
                Ok(mcp_tool_ok(&value))
            }
            Err(error) => Ok(mcp_tool_err(&error)),
        },
        "daily__get_prompt" => {
            if arguments["id"]
                .as_str()
                .and_then(|id| id.split_once('/'))
                .is_some_and(|(owner, _)| !scope.allows_plugin(owner))
            {
                return Ok(mcp_tool_err("Prompt template is unavailable."));
            }
            match crate::prompts::get(&app.store, arguments) {
                Ok(value) => Ok(mcp_tool_ok(&value)),
                Err(error) => Ok(mcp_tool_err(&error)),
            }
        }
        "daily__list_workers" => match crate::workers::directory(&app.store) {
            Ok(mut value) => {
                if let Some(workers) = value.as_object_mut() {
                    workers.retain(|owner, _| scope.allows_plugin(owner));
                }
                Ok(mcp_tool_ok(&value))
            }
            Err(error) => Ok(mcp_tool_err(&error)),
        },
        "daily__invoke_worker" => {
            if scope.require_approval_for_writes {
                return Ok(mcp_tool_err(
                    "This permission mode does not allow MCP worker delegation.",
                ));
            }
            let Some(owner) = arguments["owner"]
                .as_str()
                .filter(|id| scope.allows_plugin(id))
            else {
                return Ok(mcp_tool_err("Worker is unavailable."));
            };
            let payload = json!({
                "owner": crate::plugins::canonical_plugin_id(owner),
                "role": arguments["role"],
                "scope": arguments["scope"],
                "message": arguments["message"],
                "originTurn": scope.turn_id,
            });
            match scope.admit(|| crate::workers::send(&app.store, Some(scope.session_id), payload))
            {
                Some(Ok(value)) => Ok(mcp_tool_ok(&value)),
                Some(Err(error)) => Ok(mcp_tool_err(&error)),
                None => Ok(mcp_tool_err("This MCP turn has ended.")),
            }
        }
        _ => {
            let specs = capabilities::list_plugin_tools(
                &app.store,
                &scope.allowed_plugin_ids,
                scope.expected_object(),
            );
            let Some(spec) = specs
                .into_iter()
                .find(|candidate| candidate.mcp_name == name)
            else {
                return Err((-32602, format!("Unknown MCP tool '{name}'.")));
            };

            let dispatch =
                match scope.admit(|| capabilities::invoke_for_mcp(app, &spec, arguments, scope)) {
                    Some(Ok(dispatch)) => dispatch,
                    Some(Err(error)) => return Ok(mcp_tool_err(&error)),
                    None => return Ok(mcp_tool_err("This MCP turn has ended.")),
                };

            match dispatch {
                CapabilityDispatch::WorkflowQueued { task_id, .. } => Ok(mcp_tool_ok(&json!({
                    "status": "queued",
                    "taskId": task_id,
                }))),
                CapabilityDispatch::AwaitCall { call_id } => {
                    match capabilities::await_mcp_call_result(
                        app,
                        scope.session_id,
                        &call_id,
                        scope,
                        cancelled,
                    )
                    .await
                    {
                        Ok(value) => Ok(mcp_tool_ok(&value)),
                        Err(error) => Ok(mcp_tool_err(&error)),
                    }
                }
            }
        }
    }
}

fn mcp_tool_ok(value: &Value) -> Value {
    let text = match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false
    })
}

fn mcp_tool_err(message: &str) -> Value {
    json!({
        "content": [{ "type": "text", "text": message }],
        "isError": true
    })
}

pub(super) fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

pub(super) fn jsonrpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
}
