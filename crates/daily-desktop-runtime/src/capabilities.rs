use crate::agent::sdk::{AgentAsyncToolPending, AgentTool, AgentToolExecution, AgentToolResult};
use crate::agent::{AgentStore, ResumeRunInput, TurnStatus};
use crate::plugins::{PluginContributions, PluginToolContribution, PluginToolEffect};
use crate::runtime::context::RuntimeContext;
use crate::tasks::handle_rpc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;

const TASK_KIND: &str = "daily.capability";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ObjectRef {
    pub(crate) plugin_id: String,
    pub(crate) kind: String,
    pub(crate) id: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Call {
    tool: PluginToolContribution,
    plugin_version: String,
    provider_call: String,
    input: Value,
    target: Option<ObjectRef>,
}

pub(crate) fn validate_manifest(contributes: &PluginContributions) -> Result<(), String> {
    if contributes.tools().len() > 64 || contributes.prompts().len() > 64 {
        return Err("A plugin can declare up to 64 tools and 64 prompts.".into());
    }
    let mut ids = BTreeSet::new();
    for tool in contributes.tools() {
        if !ids.insert(&tool.id)
            || !valid_id(&tool.id)
            || tool.title.trim().is_empty()
            || tool.title.len() > 256
            || tool.description.trim().is_empty()
            || tool.description.len() > 4000
            || tool.input_schema["type"] != "object"
            || !supported_schema(&tool.input_schema)
            || tool.target_kind.as_ref().is_some_and(|kind| {
                !valid_id(kind)
                    || tool.input_schema["properties"]["target"]["type"] != "object"
                    || !tool.input_schema["required"]
                        .as_array()
                        .is_some_and(|keys| keys.contains(&json!("target")))
            })
            || (tool.delegatable
                && (tool.target_kind.is_none() || tool.effect == PluginToolEffect::Workflow))
        {
            return Err(format!("Invalid plugin tool '{}'.", tool.id));
        }
    }
    ids.clear();
    for prompt in contributes.prompts() {
        if !ids.insert(&prompt.id) || !valid_id(&prompt.id) {
            return Err(format!("Invalid plugin prompt '{}'.", prompt.id));
        }
        crate::prompts::validate_plugin_prompt(prompt)?;
    }
    Ok(())
}

fn supported_schema(schema: &Value) -> bool {
    schema.as_object().is_some_and(|fields| {
        fields.iter().all(|(key, value)| match key.as_str() {
            "type" => value.as_str().is_some_and(|kind| {
                matches!(
                    kind,
                    "object" | "array" | "string" | "integer" | "number" | "boolean" | "null"
                )
            }),
            "description" => value.is_string(),
            "properties" => value
                .as_object()
                .is_some_and(|properties| properties.values().all(supported_schema)),
            "items" => supported_schema(value),
            "required" => value.as_array().is_some_and(|keys| {
                keys.iter().all(|key| {
                    key.as_str()
                        .is_some_and(|key| schema["properties"].get(key).is_some())
                })
            }),
            "enum" => value.as_array().is_some_and(|items| !items.is_empty()),
            "additionalProperties" => value.is_boolean(),
            _ => false,
        })
    })
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == b'_' || ch == b'-')
}

pub(crate) fn ready(store: &AgentStore, owner: &str, input: Value) -> Result<Value, String> {
    let token = input["token"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .ok_or("Invalid activation token.")?;
    let ids: Vec<String> = serde_json::from_value(input["tools"].clone()).map_err(err)?;
    let plugin = store
        .state
        .lock()
        .map_err(err)?
        .plugins
        .manifest_for(owner)?;
    if ids.len() > 64
        || ids
            .iter()
            .any(|id| !plugin.contributes.tools().iter().any(|tool| &tool.id == id))
    {
        return Err("The activation registered an undeclared plugin tool.".into());
    }
    let mut handlers = store.capability_handlers.lock().map_err(err)?;
    if ids.is_empty() {
        if handlers
            .get(owner)
            .is_some_and(|(previous, _)| previous == token)
        {
            handlers.remove(owner);
        }
    } else {
        handlers.insert(owner.to_owned(), (token.to_owned(), ids));
    }
    Ok(Value::Null)
}

pub(crate) fn verify_claim(store: &AgentStore, owner: &str, claim: &Value) -> Result<(), String> {
    let id = claim["input"]["callId"]
        .as_str()
        .ok_or("The capability call is missing.")?;
    let task = claim["task"]["id"]
        .as_str()
        .ok_or("The capability task is missing.")?;
    let payload: String = store.tasks.transaction(|db| {
        db.query_row(
            "SELECT payload FROM capability_calls WHERE id=? AND owner=? AND task=?",
            params![id, owner, task],
            |r| r.get(0),
        )
        .map_err(err)
    })?;
    validate_destination(store, owner, &decode_call(&payload)?)
}

fn err(e: impl ToString) -> String {
    e.to_string()
}

fn validate_input(schema: &Value, value: &Value, path: &str) -> Result<(), String> {
    let valid = match schema["type"].as_str() {
        Some("object") => value.is_object(),
        Some("array") => value.is_array(),
        Some("string") => value.is_string(),
        Some("integer") => value.is_i64() || value.is_u64(),
        Some("number") => value.is_number(),
        Some("boolean") => value.is_boolean(),
        Some("null") => value.is_null(),
        None => true,
        _ => false,
    };
    if !valid
        || schema["enum"]
            .as_array()
            .is_some_and(|choices| !choices.contains(value))
    {
        return Err(format!("Invalid tool argument {path}."));
    }
    if let Some(obj) = value.as_object() {
        if let Some(required) = schema["required"].as_array() {
            for key in required.iter().filter_map(Value::as_str) {
                if !obj.contains_key(key) {
                    return Err(format!("Missing tool argument {path}.{key}."));
                }
            }
        }
        for (key, item) in obj {
            if let Some(field) = schema["properties"].get(key) {
                validate_input(field, item, &format!("{path}.{key}"))?;
            } else if schema["additionalProperties"] == false {
                return Err(format!("Unknown tool argument {path}.{key}."));
            }
        }
    } else if let (Some(items), Some(item_schema)) = (value.as_array(), schema.get("items")) {
        for item in items {
            validate_input(item_schema, item, path)?;
        }
    }
    Ok(())
}

fn validate_destination(store: &AgentStore, owner: &str, call: &Call) -> Result<(), String> {
    let plugin = store
        .state
        .lock()
        .map_err(err)?
        .plugins
        .manifest_for(owner)?;
    if !plugin.enabled
        || plugin.version != call.plugin_version
        || !plugin.contributes.tools().contains(&call.tool)
    {
        return Err("The plugin tool changed or is unavailable.".into());
    }
    Ok(())
}

fn enqueue(db: &Connection, id: &str, owner: &str, call: &Call) -> Result<Value, String> {
    let snapshot = handle_rpc(
        db,
        owner,
        "tasks.submit",
        json!({
            "kind":TASK_KIND, "title":call.tool.title, "scope":call.target.as_ref().map(|target| &target.id),
            "requestKey":id, "input":{"toolId":call.tool.id,"args":call.input,"callId":id}
        }),
    )?;
    db.execute(
        "UPDATE capability_calls SET task=?,status='queued' WHERE id=?",
        params![snapshot["id"].as_str(), id],
    )
    .map_err(err)?;
    Ok(snapshot)
}

fn queue_call(
    store: &AgentStore,
    owner: &str,
    session: u64,
    turn: u64,
    id: &str,
    call: &Call,
    delegated: bool,
) -> Result<Value, String> {
    store.tasks.transaction(|db| {
        let target = json!(call.target).to_string();
        let needs_grant = delegated && call.tool.effect != PluginToolEffect::Read;
        let granted = !needs_grant || db.query_row(
            "SELECT EXISTS(SELECT 1 FROM capability_grants WHERE session=? AND turn=? AND owner=? AND tool=? AND target=?)",
            params![session as i64, turn as i64, owner, call.tool.id, target], |r| r.get::<_, bool>(0),
        ).map_err(err)?;
        let payload = json!(call).to_string();
        db.execute("INSERT OR IGNORE INTO capability_calls(id,session,turn,owner,payload,status) VALUES(?,?,?,?,?,?)",
            params![id, session as i64, turn as i64, owner, payload, if granted { "new" } else { "approval" }]).map_err(err)?;
        let (stored, status, task) = db.query_row(
            "SELECT payload,status,task FROM capability_calls WHERE id=?", [id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?)),
        ).map_err(err)?;
        if stored != payload { return Err("This tool call was already bound to different arguments.".into()); }
        if status == "new" { enqueue(db, id, owner, call) }
        else { Ok(json!({"id":task,"status":status})) }
    })
}

pub(crate) fn tools(app: &RuntimeContext, session: u64, turn: u64) -> Vec<AgentTool> {
    let store = app.state();
    let emit = app.emit_event.clone();
    let Ok(state) = store.state.lock() else {
        return Vec::new();
    };
    let manifests = state.plugins.installed_manifests();
    drop(state);
    manifests
        .into_iter()
        .filter(|p| p.enabled)
        .flat_map(|plugin| {
            let store = store.clone();
            let emit = emit.clone();
            plugin
                .contributes
                .tools
                .unwrap_or_default()
                .into_iter()
                .map(move |tool| {
                    let store = store.clone();
                    let emit = emit.clone();
                    let owner = plugin.identifier.clone();
                    let version = plugin.version.clone();
                    let id = format!("plugin.{}.{}", owner, tool.id);
                    let delegated = tool.delegatable;
                    let title = tool.title.clone();
                    let description = format!("{} ({})", tool.description, plugin.name);
                    let schema = tool.input_schema.clone();
                    let bound = AgentTool::new_with_execution(
                        id,
                        title,
                        description,
                        schema,
                        move |invocation| {
                            validate_input(&tool.input_schema, &invocation.input, "input")?;
                            if invocation.input.to_string().len() > 256 * 1024 {
                                return Err("Tool arguments are too large.".into());
                            }
                            let target = if let Some(kind) = &tool.target_kind {
                                let target: ObjectRef =
                                    serde_json::from_value(invocation.input["target"].clone())
                                        .map_err(err)?;
                                if target.kind != *kind
                                    || target.plugin_id != owner
                                    || target.id.trim().is_empty()
                                    || target.id.len() > 256
                                {
                                    return Err("Tool target is invalid for this plugin.".into());
                                }
                                Some(target)
                            } else {
                                None
                            };
                            if let Some(scope) = &invocation.delegated_scope {
                                if !tool.delegatable || !scope.contains(&json!(target)) {
                                    return Err(
                                        "This object is outside the delegated tool scope.".into()
                                    );
                                }
                            }
                            let record = invocation
                                .invocation
                                .ok_or("Tool call identity is unavailable.")?;
                            let key = call_key(&record.run_id, record.ply, record.index);
                            let call = Call {
                                tool: tool.clone(),
                                plugin_version: version.clone(),
                                provider_call: record.call_id,
                                input: invocation.input,
                                target,
                            };
                            validate_destination(&store, &owner, &call)?;
                            let available = store
                                .capability_handlers
                                .lock()
                                .map_err(err)?
                                .get(&owner)
                                .is_some_and(|(_, ids)| ids.contains(&tool.id));
                            if !available {
                                return Err(
                                    "The plugin tool is still loading or unavailable.".into()
                                );
                            }
                            let task = queue_call(
                                &store,
                                &owner,
                                session,
                                turn,
                                &key,
                                &call,
                                invocation.delegated_scope.is_some(),
                            )?;
                            let _ = emit("capabilities://changed", json!({"sessionId":session}));
                            if tool.effect == PluginToolEffect::Workflow {
                                return Ok(AgentToolExecution::Completed(AgentToolResult::new(
                                    json!({"status":"queued","taskId":task["id"]}).to_string(),
                                )));
                            }
                            Ok(AgentToolExecution::Pending(
                                AgentAsyncToolPending::with_metadata(
                                    tool.title.clone(),
                                    json!({"capabilityCall":key}),
                                ),
                            ))
                        },
                    );
                    if delegated {
                        bound.with_delegated_object_scope()
                    } else {
                        bound.parent_only()
                    }
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

fn decode_call(input: &str) -> Result<Call, String> {
    serde_json::from_str(input).map_err(err)
}

pub(crate) fn runs(store: &AgentStore, input: Value) -> Result<Value, String> {
    let session = input["sessionId"]
        .as_u64()
        .ok_or("Select a conversation.")?;
    let views = store
        .state
        .lock()
        .map_err(err)?
        .plugins
        .installed_manifests()
        .into_iter()
        .filter_map(|plugin| {
            let view = plugin.contributes.views.into_iter().next()?;
            plugin.enabled.then_some((plugin.identifier, view.id))
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    store.tasks.transaction(|db| {
        let mut query = db.prepare(
            "SELECT c.id,c.turn,c.owner,c.payload,c.status,t.summary FROM capability_calls c
             LEFT JOIN tasks t ON c.task=t.id WHERE c.session=? AND json_extract(c.payload,'$.tool.effect')!='read'
             ORDER BY c.rowid DESC LIMIT 100")
            .map_err(err)?;
        let records = query.query_map([session as i64], |r| Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?,
            r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,Option<String>>(5)?))).map_err(err)?;
        let mut cards = Vec::new();
        for record in records {
            let (id, turn_id, owner, payload, status, task) = record.map_err(err)?;
            let call = decode_call(&payload)?;
            let task: Value = task.as_deref().map(serde_json::from_str).transpose().map_err(err)?.unwrap_or_default();
            let workbench = if call.tool.effect == PluginToolEffect::Workflow && task["artifact"].is_null() {
                views.get(&owner).zip(call.target.as_ref()).map(|(view, object)| json!({
                    "viewId":view, "target":{"kind":object.kind,"id":object.id}, "title":call.tool.title
                }))
            } else { None };
            cards.push(json!({"id":id,"turnId":turn_id,"pluginId":owner,"title":call.tool.title,"target":call.target,
                "status":task["status"].as_str().unwrap_or(&status),"taskId":task["id"],"artifact":task["artifact"],
                "progress":task["progress"],"result":task["result"],"error":task["error"],"workbench":workbench}));
        }
        Ok(cards)
    }).map(|cards| json!({"runs":cards,"object":last_object(store, session)}))
}

pub(crate) fn decide(app: &RuntimeContext, input: Value) -> Result<Value, String> {
    let id = input["id"].as_str().ok_or("Select a tool request.")?;
    let accept = input["allow"]
        .as_bool()
        .ok_or("Choose whether to authorize the tool.")?;
    let (session, turn, owner, payload, status) = app.store.tasks.transaction(|db| {
        db.query_row(
            "SELECT session,turn,owner,payload,status FROM capability_calls WHERE id=?",
            [id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        )
        .map_err(err)
    })?;
    if status != "approval" || !awaiting(&app.store, session as u64, turn as u64, id) {
        return Err("This tool is no longer waiting for approval.".into());
    }
    let call = decode_call(&payload)?;
    if accept {
        validate_destination(&app.store, &owner, &call)?;
    }
    app.store.tasks.transaction(|db| {
        let status = if accept { "new" } else { "denied" };
        if db
            .execute(
                "UPDATE capability_calls SET status=? WHERE id=? AND status='approval'",
                params![status, id],
            )
            .map_err(err)?
            != 1
        {
            return Err("The tool authorization was already handled.".into());
        }
        if accept {
            db.execute(
                "INSERT OR IGNORE INTO capability_grants VALUES(?,?,?,?,?)",
                params![
                    session,
                    turn,
                    owner,
                    call.tool.id,
                    json!(call.target).to_string()
                ],
            )
            .map_err(err)?;
            enqueue(db, id, &owner, &call)?;
        }
        Ok(Value::Null)
    })
}

pub(crate) fn respond(app: &RuntimeContext, input: Value) -> Result<Value, String> {
    let id = input["id"].as_str().ok_or("Select a tool request.")?;
    let message = input["message"]
        .as_str()
        .filter(|text| !text.trim().is_empty() && text.len() <= 64 * 1024)
        .ok_or("Enter a reply.")?;
    app.store.tasks.transaction(|db| {
        let (owner, task): (String, String) = db
            .query_row(
                "SELECT owner,task FROM capability_calls WHERE id=?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(err)?;
        let current = handle_rpc(db, &owner, "tasks.get", json!({"taskId":task}))?;
        if matches!(
            current["result"]["reason"].as_str(),
            Some("external" | "configuration" | "budget" | "project_changed")
        ) {
            return Err(
                "Open the plugin workbench to provide the required files or settings.".into(),
            );
        }
        handle_rpc(
            db,
            &owner,
            "tasks.resume",
            json!({"taskId":task,"input":{"result":message}}),
        )
    })
}

fn awaiting(store: &AgentStore, session: u64, turn: u64, id: &str) -> bool {
    store.state.lock().ok().is_some_and(|state| {
        state.session(session).is_some_and(|s| {
            s.running_turn_id.is_none()
                && s.turns.iter().any(|t| {
                    t.id == turn
                        && matches!(t.status, TurnStatus::WaitingAsyncTool)
                        && t.pending_async_tool
                            .as_ref()
                            .is_some_and(|p| p.metadata["capabilityCall"] == id)
                })
        })
    })
}

pub(crate) fn deliver(app: &RuntimeContext) -> Result<(), String> {
    let results = app.store.tasks.transaction(|db| {
        let mut query = db.prepare(
            "SELECT c.id,c.session,c.turn,c.owner,c.payload,c.status,c.task,COALESCE(json_extract(t.summary,'$.status'),'')
             FROM capability_calls c LEFT JOIN tasks t ON c.task=t.id WHERE c.delivered=0 ORDER BY c.rowid DESC LIMIT 100"
        ).map_err(err)?;
        let rows = query.query_map([], |r| Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,
            r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,String>(5)?,r.get::<_,Option<String>>(6)?,r.get::<_,String>(7)?))).map_err(err)?;
        rows.collect::<Result<Vec<_>,_>>().map_err(err)
    })?;
    for (id, session, turn, owner, payload, status, task_id, task_status) in results {
        let call = decode_call(&payload)?;
        if call.tool.effect == PluginToolEffect::Workflow {
            mark_delivered(&app.store, &id)?;
            continue;
        }
        if !awaiting(&app.store, session as u64, turn as u64, &id) {
            continue;
        }
        let (ok, result) = if status == "denied" {
            (
                false,
                json!({"error":"The user declined delegated write access."}),
            )
        } else if let Err(error) = validate_destination(&app.store, &owner, &call) {
            if let Some(task) = &task_id {
                let _ = app
                    .store
                    .tasks
                    .rpc(&owner, "tasks.cancel", json!({"taskId":task}));
            }
            (false, json!({"error":error}))
        } else if matches!(
            task_status.as_str(),
            "completed" | "failed" | "cancelled" | "interrupted"
        ) {
            if task_status == "interrupted" && call.tool.effect != PluginToolEffect::Read {
                continue;
            }
            let task = app
                .store
                .tasks
                .rpc(&owner, "tasks.get", json!({"taskId":task_id}))?;
            if task_status == "completed"
                && task["result"].to_string().len() > crate::limits::MAX_ASYNC_TOOL_RESULT_BYTES
            {
                (
                    false,
                    json!({"error":"The tool result is too large. Request a smaller page."}),
                )
            } else if task_status == "completed" {
                (true, task["result"].clone())
            } else {
                (
                    false,
                    json!({"status":task_status,"taskId":task_id,"error":task["error"]}),
                )
            }
        } else {
            continue;
        };
        let resumed = crate::agent::turn::start::start_capability_resume(
            app,
            &app.store,
            ResumeRunInput {
                session_id: session as u64,
                turn_id: turn as u64,
                result: result.to_string(),
                ok,
                metadata: Some(json!({"capabilityCall":id,"callId":call.provider_call})),
            },
        );
        if resumed.is_ok() {
            mark_delivered(&app.store, &id)?;
        }
    }
    Ok(())
}

pub(crate) fn call_key(run_id: &str, step: usize, index: usize) -> String {
    format!("cap-{run_id}-{step}-{index}")
}

pub(crate) fn reattach(
    store: &AgentStore,
    session: u64,
    turn: u64,
    id: &str,
) -> Result<bool, String> {
    store.tasks.transaction(|db| {
        db.execute(
            "UPDATE capability_calls SET delivered=0 WHERE id=? AND session=? AND turn=?",
            params![id, session as i64, turn as i64],
        )
        .map(|count| count == 1)
        .map_err(err)
    })
}

fn mark_delivered(store: &AgentStore, id: &str) -> Result<(), String> {
    store.tasks.transaction(|db| {
        db.execute("UPDATE capability_calls SET delivered=1 WHERE id=?", [id])
            .map(|_| ())
            .map_err(err)
    })
}

pub(crate) fn last_object(store: &AgentStore, session: u64) -> Option<ObjectRef> {
    store.tasks.transaction(|db| {
        let focus: Option<(String, i64)> = db.query_row(
            "SELECT object,after_turn FROM capability_focus WHERE session=?", [session as i64], |r| Ok((r.get(0)?,r.get(1)?))
        ).optional().map_err(err)?;
        let after_turn = focus.as_ref().map_or(0, |(_, turn)| *turn);
        let result: Option<(String, String)> = db.query_row(
            "SELECT c.owner,json_extract(t.summary,'$.artifact.target') FROM capability_calls c
             JOIN tasks t ON c.task=t.id WHERE c.session=? AND json_extract(t.summary,'$.artifact.target') IS NOT NULL
             AND c.turn>? AND json_extract(c.payload,'$.tool.effect') IN ('write','proposal')
             AND json_extract(t.summary,'$.artifact.target.kind') != 'proposal'
             ORDER BY c.turn DESC,c.rowid DESC LIMIT 1", params![session as i64, after_turn], |r| Ok((r.get(0)?,r.get(1)?))).optional().map_err(err)?;
        if let Some((owner, target)) = result {
            let mut reference: Value = serde_json::from_str(&target).map_err(err)?;
            reference["pluginId"] = json!(owner);
            return serde_json::from_value(reference).map_err(err);
        }
        focus.map(|(object, _)| serde_json::from_str::<Option<ObjectRef>>(&object).map_err(err)).transpose().map(Option::flatten)
    }).ok().flatten()
}

fn validated_ref(store: &AgentStore, value: &Value) -> Result<ObjectRef, String> {
    let object: ObjectRef = serde_json::from_value(value.clone()).map_err(err)?;
    let plugin = store
        .state
        .lock()
        .map_err(err)?
        .plugins
        .manifest_for(&object.plugin_id)?;
    if !plugin.enabled
        || object.kind.is_empty()
        || object.kind.len() > 80
        || object.id.is_empty()
        || object.id.len() > 256
    {
        return Err("This plugin object is unavailable.".into());
    }
    Ok(object)
}

pub(crate) fn set_focus(app: &RuntimeContext, input: Value) -> Result<Value, String> {
    let store = &app.store;
    let session_id = input["sessionId"]
        .as_u64()
        .ok_or("Select a conversation.")?;
    let object = if input["object"].is_null() {
        None
    } else {
        Some(validated_ref(store, &input["object"])?)
    };
    let after = {
        let state = store.state.lock().map_err(err)?;
        let session = state.session(session_id).ok_or("Conversation not found.")?;
        session.turns.last().map_or(0, |turn| turn.id)
    };
    let object = store.tasks.transaction(|db| {
        db.execute("INSERT INTO capability_focus VALUES(?,?,?,?) ON CONFLICT(session) DO UPDATE SET object=excluded.object,after_turn=excluded.after_turn,updated=excluded.updated",
            params![session_id as i64, json!(object).to_string(), after as i64, crate::util::unix_timestamp() as i64]).map_err(err)?;
        Ok(json!(object))
    })?;
    let _ = app.emit("capabilities://changed", json!({"sessionId":session_id}));
    Ok(object)
}

pub(crate) fn conversation(store: &AgentStore, input: Value) -> Result<Value, String> {
    let object = validated_ref(store, &input["object"])?;
    let sessions = store.tasks.transaction(|db| {
        let mut statement = db.prepare("SELECT session FROM (
            SELECT session,updated AS touched FROM capability_focus WHERE object=?
            UNION ALL SELECT c.session,json_extract(t.summary,'$.updatedAt') FROM capability_calls c JOIN tasks t ON c.task=t.id
            WHERE c.owner=? AND json_extract(t.summary,'$.artifact.target.kind')=? AND json_extract(t.summary,'$.artifact.target.id')=?
        ) ORDER BY touched DESC LIMIT 30").map_err(err)?;
        let rows = statement.query_map(params![json!(object).to_string(), object.plugin_id, object.kind, object.id], |r| r.get::<_,i64>(0)).map_err(err)?;
        rows.collect::<Result<Vec<_>,_>>().map_err(err)
    })?;
    let state = store.state.lock().map_err(err)?;
    let session = input["sourceSessionId"]
        .as_u64()
        .into_iter()
        .chain(sessions.into_iter().map(|id| id as u64))
        .find(|id| state.session(*id).is_some());
    Ok(json!(session))
}
