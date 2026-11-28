use crate::agent::sdk::{AgentAsyncToolPending, AgentTool, AgentToolExecution, AgentToolResult};
use crate::agent::{AgentStore, ResumeRunInput, TurnStatus};
use crate::fs_utils::sandbox::is_safe_nonempty_relative_path;
use crate::plugins::{PluginContributions, PluginToolContribution, PluginToolEffect};
use crate::runtime::context::RuntimeContext;
use crate::tasks::handle_rpc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const TASK_KIND: &str = "daily.capability";
static NEXT_MCP_CALL_SEQ: AtomicU64 = AtomicU64::new(1);

/// Execution origin of a persisted capability call, decoded from its durable ID format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CallOrigin {
    Native,
    McpInteractive,
    McpWorker,
}

impl CallOrigin {
    fn from_call_id(id: &str) -> Self {
        if id.starts_with("mcp-worker-") {
            Self::McpWorker
        } else if id.starts_with("mcp-") {
            Self::McpInteractive
        } else {
            Self::Native
        }
    }
}

#[derive(Clone)]
pub(crate) struct CapabilityToolSpec {
    pub(crate) plugin_id: String,
    pub(crate) plugin_name: String,
    plugin_version: String,
    pub(crate) mcp_name: String,
    pub(crate) tool: PluginToolContribution,
}

#[derive(Clone, Debug)]
pub(crate) enum CapabilityDispatch {
    WorkflowQueued { task_id: Option<String> },
    AwaitCall { call_id: String },
}

pub(crate) fn sanitize_mcp_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "unknown".into()
    } else {
        out
    }
}

pub(crate) fn mcp_tool_name(plugin_id: &str, tool_id: &str) -> String {
    format!(
        "daily__{}__{}",
        sanitize_mcp_segment(plugin_id),
        sanitize_mcp_segment(tool_id)
    )
}

pub(crate) fn list_plugin_tools(
    store: &AgentStore,
    plugin_ids: &[String],
    expected_object: Option<&ObjectRef>,
) -> Vec<CapabilityToolSpec> {
    let Ok(state) = store.state.lock() else {
        return Vec::new();
    };
    let manifests = state.plugins.prompt_manifests(plugin_ids);
    drop(state);

    manifests
        .into_iter()
        .flat_map(|plugin| {
            let owner = plugin.identifier.clone();
            plugin
                .contributes
                .tools
                .unwrap_or_default()
                .into_iter()
                .filter(move |tool| {
                    tool.target_kind
                        .as_ref()
                        .zip(expected_object)
                        .is_none_or(|(kind, object)| {
                            kind == &object.kind && owner == object.plugin_id
                        })
                })
                .map(move |tool| CapabilityToolSpec {
                    mcp_name: mcp_tool_name(&plugin.identifier, &tool.id),
                    plugin_id: plugin.identifier.clone(),
                    plugin_name: plugin.name.clone(),
                    plugin_version: plugin.version.clone(),
                    tool,
                })
        })
        .collect()
}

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
    if contributes.skills().len() > 32 {
        return Err("A plugin can declare up to 32 skills.".into());
    }
    ids.clear();
    for skill in contributes.skills() {
        if !ids.insert(&skill.id)
            || !valid_id(&skill.id)
            || skill.name.trim().is_empty()
            || skill.name.len() > 128
            || skill.description.trim().is_empty()
            || skill.description.len() > 1024
            || !is_safe_nonempty_relative_path(&skill.path)
        {
            return Err(format!("Invalid plugin skill '{}'.", skill.id));
        }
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
    crate::util::valid_slug_id(id)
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
    let payload: String = store.tasks.query(|db| {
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
    require_approval: bool,
) -> Result<Value, String> {
    store.tasks.transaction(|db| {
        let needs_approval = require_approval && call.tool.effect != PluginToolEffect::Read;
        let payload = json!(call).to_string();
        db.execute("INSERT OR IGNORE INTO capability_calls(id,session,turn,owner,payload,status) VALUES(?,?,?,?,?,?)",
            params![id, session as i64, turn as i64, owner, payload, if needs_approval { "approval" } else { "new" }]).map_err(err)?;
        let (stored, status, task) = db.query_row(
            "SELECT payload,status,task FROM capability_calls WHERE id=?", [id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?)),
        ).map_err(err)?;
        if stored != payload { return Err("This tool call was already bound to different arguments.".into()); }
        if status == "new" { enqueue(db, id, owner, call) }
        else { Ok(json!({"id":task,"status":status})) }
    })
}

struct CallScope<'a> {
    session_id: u64,
    turn_id: u64,
    expected_object: Option<&'a ObjectRef>,
    delegated_objects: Option<&'a [Value]>,
    require_approval: bool,
}

impl CapabilityToolSpec {
    fn dispatch(
        &self,
        app: &RuntimeContext,
        scope: CallScope<'_>,
        key: &str,
        provider_call: String,
        input: Value,
    ) -> Result<CapabilityDispatch, String> {
        let store = &app.store;
        let tool = &self.tool;
        let owner = &self.plugin_id;
        if !is_turn_running(store, scope.session_id, scope.turn_id) {
            return Err("This tool's turn has ended.".into());
        }
        validate_input(&tool.input_schema, &input, "input")?;
        if input.to_string().len() > 256 * 1024 {
            return Err("Tool arguments are too large.".into());
        }
        let target = if let Some(kind) = &tool.target_kind {
            let target: ObjectRef = serde_json::from_value(input["target"].clone()).map_err(err)?;
            if target.kind != *kind
                || target.plugin_id != *owner
                || target.id.trim().is_empty()
                || target.id.len() > 256
            {
                return Err("Tool target is invalid for this plugin.".into());
            }
            Some(target)
        } else {
            None
        };
        if let Some(objects) = scope.delegated_objects {
            if !tool.delegatable || !objects.contains(&json!(target)) {
                return Err("This object is outside the delegated tool scope.".into());
            }
        }
        if target
            .as_ref()
            .zip(scope.expected_object)
            .is_some_and(|(target, expected)| target != expected)
        {
            return Err("This object is outside the Worker's assigned scope.".into());
        }
        let call = Call {
            tool: tool.clone(),
            plugin_version: self.plugin_version.clone(),
            provider_call,
            input,
            target,
        };
        validate_destination(store, owner, &call)?;
        let available = store
            .capability_handlers
            .lock()
            .map_err(err)?
            .get(owner)
            .is_some_and(|(_, ids)| ids.contains(&tool.id));
        if !available {
            return Err("The plugin tool is still loading or unavailable.".into());
        }
        let task = queue_call(
            store,
            owner,
            scope.session_id,
            scope.turn_id,
            key,
            &call,
            scope.require_approval || scope.delegated_objects.is_some(),
        )?;
        let _ = app.emit(
            daily_app_protocol::events::EVENT_CAPABILITIES_CHANGED,
            json!({"sessionId": scope.session_id}),
        );
        if tool.effect == PluginToolEffect::Workflow && task["status"] != "approval" {
            mark_delivered(store, key)?;
            return Ok(CapabilityDispatch::WorkflowQueued {
                task_id: task["id"].as_str().map(str::to_owned),
            });
        }
        Ok(CapabilityDispatch::AwaitCall {
            call_id: key.to_owned(),
        })
    }
}

pub(crate) fn object_ref_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "pluginId": { "type": "string" },
            "kind": { "type": "string" },
            "id": { "type": "string" }
        },
        "required": ["pluginId", "kind", "id"],
        "additionalProperties": false
    })
}

pub(crate) fn tools(
    app: &RuntimeContext,
    session_id: u64,
    turn_id: u64,
    plugin_ids: &[String],
    require_approval: bool,
    expected_object: Option<&ObjectRef>,
) -> Vec<AgentTool> {
    list_plugin_tools(&app.store, plugin_ids, expected_object)
        .into_iter()
        .map(|spec| {
            let app = app.clone();
            let expected_object = expected_object.cloned();
            let delegated = spec.tool.delegatable;
            let bound = AgentTool::new_with_execution(
                format!("plugin.{}.{}", spec.plugin_id, spec.tool.id),
                spec.tool.title.clone(),
                format!("{} ({})", spec.tool.description, spec.plugin_name),
                spec.tool.input_schema.clone(),
                move |invocation| {
                    let record = invocation
                        .invocation
                        .ok_or("Tool call identity is unavailable.")?;
                    let key = call_key(&record.run_id, record.ply, record.index);
                    let scope = CallScope {
                        session_id,
                        turn_id,
                        expected_object: expected_object.as_ref(),
                        delegated_objects: invocation.delegated_scope.as_deref(),
                        require_approval,
                    };
                    match spec.dispatch(&app, scope, &key, record.call_id, invocation.input)? {
                        CapabilityDispatch::WorkflowQueued { task_id } => {
                            Ok(AgentToolExecution::Completed(AgentToolResult::new(
                                json!({"status":"queued","taskId":task_id}).to_string(),
                            )))
                        }
                        CapabilityDispatch::AwaitCall { call_id } => Ok(
                            AgentToolExecution::Pending(AgentAsyncToolPending::with_metadata(
                                spec.tool.title.clone(),
                                json!({"capabilityCall":call_id}),
                            )),
                        ),
                    }
                },
            );
            if delegated {
                bound.with_delegated_scope()
            } else {
                bound.parent_only()
            }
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
    store.tasks.query(|db| {
        let mut query = db.prepare(
            "SELECT c.id,CASE WHEN c.session=?1 THEN c.turn ELSE COALESCE(m.origin_turn,0) END,c.owner,c.payload,c.status,t.summary,c.session!=?1 FROM capability_calls c
             LEFT JOIN tasks t ON c.task=t.id
             LEFT JOIN worker_agent_turns a ON a.session=c.session AND a.turn=c.turn
             LEFT JOIN worker_messages m ON m.rowid=a.message
             WHERE (c.session=?1 OR m.parent=?1) AND json_extract(c.payload,'$.tool.effect')!='read'
             ORDER BY c.rowid DESC LIMIT 100")
            .map_err(err)?;
        let records = query.query_map([session as i64], |r| Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?,
            r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,Option<String>>(5)?,r.get::<_,bool>(6)?))).map_err(err)?;
        let mut cards = Vec::new();
        for record in records {
            let (id, turn_id, owner, payload, status, task, delegated) = record.map_err(err)?;
            let call = decode_call(&payload)?;
            let task: Value = task.as_deref().map(serde_json::from_str).transpose().map_err(err)?.unwrap_or_default();
            let workbench = if call.tool.effect == PluginToolEffect::Workflow && task["artifact"].is_null() {
                views.get(&owner).zip(call.target.as_ref()).map(|(view, object)| json!({
                    "viewId":view, "target":{"kind":object.kind,"id":object.id}, "title":call.tool.title
                }))
            } else { None };
            let workflow_input = if status == "approval" && call.tool.effect == PluginToolEffect::Workflow {
                call.input.as_object().cloned().map(|mut fields| {
                    fields.remove("target");
                    fields
                }).filter(|fields| !fields.is_empty())
            } else { None };
            cards.push(json!({"id":id,"turnId":turn_id,"pluginId":owner,"title":call.tool.title,"target":call.target,
                "delegated":delegated,"workflowInput":workflow_input,
                "status":task["status"].as_str().unwrap_or(&status),"taskId":task["id"],"artifact":task["artifact"],
                "progress":task["progress"],"result":task["result"],"error":task["error"],"workbench":workbench}));
        }
        Ok(cards)
    }).map(|cards| json!({"runs":cards,"object":last_object(store, session)}))
}

pub(crate) fn cancel_worker_calls(store: &AgentStore, session: u64) -> Result<(), String> {
    store.tasks.transaction(|db| {
        db.execute("UPDATE worker_questions SET delivered=1 WHERE session=? AND delivered=0",
            [session as i64]).map_err(err)?;
        db.execute(
            "UPDATE capability_calls SET status='denied',delivered=1 WHERE session=? AND status='approval'",
            [session as i64],
        ).map_err(err)?;
        let mut query = db.prepare(
            "SELECT owner,task FROM capability_calls WHERE session=? AND task IS NOT NULL AND delivered=0"
        ).map_err(err)?;
        let tasks = query.query_map([session as i64], |row| Ok((row.get::<_,String>(0)?, row.get::<_,String>(1)?)))
            .map_err(err)?.collect::<Result<Vec<_>, _>>().map_err(err)?;
        for (owner, task) in tasks {
            handle_rpc(db, &owner, "tasks.cancel", json!({"taskId":task}))?;
        }
        Ok(())
    })
}

pub(crate) fn decide(app: &RuntimeContext, input: Value) -> Result<Value, String> {
    let id = input["id"].as_str().ok_or("Select a tool request.")?;
    let accept = input["allow"]
        .as_bool()
        .ok_or("Choose whether to authorize the tool.")?;
    let (session, turn, owner, payload, status) = app.store.tasks.query(|db| {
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
    let inactive = || "This tool is no longer waiting for approval.".to_string();
    if status != "approval" {
        return Err(inactive());
    }
    let apply_decision = || {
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
                enqueue(db, id, &owner, &call)?;
            }
            Ok(Value::Null)
        })
    };
    let out = match CallOrigin::from_call_id(id) {
        CallOrigin::McpWorker => {
            if !worker_call_is_active(&app.store, session, turn)? {
                return Err(inactive());
            }
            apply_decision()?
        }
        CallOrigin::McpInteractive => app
            .store
            .mcp
            .admit_turn(session as u64, turn as u64, || {
                if !is_turn_running(&app.store, session as u64, turn as u64) {
                    return Err(inactive());
                }
                apply_decision()
            })
            .ok_or_else(inactive)??,
        CallOrigin::Native => {
            if awaiting(&app.store, session as u64, turn as u64, id) {
                apply_decision()?
            } else {
                return Err(inactive());
            }
        }
    };
    let _ = app.emit(
        daily_app_protocol::events::EVENT_CAPABILITIES_CHANGED,
        json!({"sessionId": session}),
    );
    Ok(out)
}

fn worker_call_is_active(store: &AgentStore, session: i64, turn: i64) -> Result<bool, String> {
    store.tasks.query(|db| db.query_row(
        "SELECT EXISTS(SELECT 1 FROM worker_agent_turns a JOIN worker_messages m ON m.rowid=a.message
         JOIN tasks t ON t.id=m.task WHERE a.session=? AND a.turn=?
         AND json_extract(t.summary,'$.status') IN ('running','waiting_input','interrupted'))",
        params![session, turn], |row| row.get(0),
    ).map_err(err))
}

pub(crate) fn respond(app: &RuntimeContext, input: Value) -> Result<Value, String> {
    let id = input["id"].as_str().ok_or("Select a tool request.")?;
    let message = input["message"]
        .as_str()
        .filter(|text| !text.trim().is_empty() && text.len() <= 64 * 1024)
        .ok_or("Enter a reply.")?;
    let (session, result) = app.store.tasks.transaction(|db| {
        let (session, owner, task): (i64, String, String) = db
            .query_row(
                "SELECT session,owner,task FROM capability_calls WHERE id=?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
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
        let resumed = handle_rpc(
            db,
            &owner,
            "tasks.resume",
            json!({"taskId":task,"input":{"result":message}}),
        )?;
        Ok((session, resumed))
    })?;
    let _ = app.emit(
        daily_app_protocol::events::EVENT_CAPABILITIES_CHANGED,
        json!({"sessionId": session}),
    );
    Ok(result)
}

pub(crate) fn is_turn_running(store: &AgentStore, session: u64, turn: u64) -> bool {
    store.state.lock().ok().is_some_and(|state| {
        state.session(session).is_some_and(|s| {
            s.running_turn_id == Some(turn)
                && s.turns.iter().any(|t| {
                    t.id == turn && matches!(t.status, TurnStatus::Queued | TurnStatus::Running)
                })
        })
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

pub(crate) fn invoke_for_mcp(
    app: &RuntimeContext,
    tool: &CapabilityToolSpec,
    input: Value,
    scope: &crate::mcp::McpTurnScope,
) -> Result<CapabilityDispatch, String> {
    let session_id = scope.session_id;
    let turn_id = scope.turn_id;
    let key = if scope.worker {
        use std::hash::{Hash, Hasher};
        let mut hash = std::hash::DefaultHasher::new();
        (&tool.plugin_id, tool.tool.id.as_str(), input.to_string()).hash(&mut hash);
        format!("mcp-worker-{session_id}-{turn_id}-{}", hash.finish())
    } else {
        let seq = NEXT_MCP_CALL_SEQ.fetch_add(1, Ordering::Relaxed);
        format!("mcp-{}-{seq}", crate::util::unique_stamp())
    };
    tool.dispatch(
        app,
        CallScope {
            session_id,
            turn_id,
            expected_object: scope.expected_object(),
            delegated_objects: None,
            require_approval: scope.require_approval_for_writes,
        },
        &key,
        key.clone(),
        input,
    )
}

pub(crate) async fn await_mcp_call_result(
    app: &RuntimeContext,
    session_id: u64,
    call_id: &str,
    scope: &crate::mcp::McpTurnScope,
    mut cancelled: tokio::sync::watch::Receiver<bool>,
) -> Result<Value, String> {
    let store = &app.store;
    let mut closed = scope.closed.subscribe();
    let notify = store.tasks.notify_handle();
    loop {
        let task_notified = notify.notified();
        tokio::pin!(task_notified);
        task_notified.as_mut().enable();
        if *closed.borrow() || *cancelled.borrow() {
            if CallOrigin::from_call_id(call_id) != CallOrigin::McpWorker {
                cancel_mcp_call(app, session_id, call_id)?;
            }
            return Err("Tool call cancelled.".into());
        }

        let row: Option<(String, String, String, Option<String>, String)> =
            store.tasks.query(|db| {
                db.query_row(
                    "SELECT c.owner,c.payload,c.status,c.task,COALESCE(json_extract(t.summary,'$.status'),'')
                     FROM capability_calls c LEFT JOIN tasks t ON c.task=t.id WHERE c.id=? AND c.session=?",
                    params![call_id, session_id as i64],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                        ))
                    },
                )
                .optional()
                .map_err(err)
            })?;

        let Some((owner, payload, status, task_id, task_status)) = row else {
            return Err("Capability call record disappeared.".into());
        };
        let call = decode_call(&payload)?;

        if scope.worker && (status == "approval" || task_status == "waiting_input") {
            scope.deferred.send_if_modified(|slot| {
                if slot.is_some() {
                    return false;
                }
                *slot = Some(crate::mcp::DeferredCall {
                    id: call_id.to_owned(),
                    title: call.tool.title.clone(),
                    tool_id: mcp_tool_name(&owner, &call.tool.id),
                    input: call.input.clone(),
                    message: "Waiting for a plugin tool decision.".into(),
                });
                true
            });
        }

        if status == "denied" {
            let _ = mark_delivered(store, call_id);
            let _ = app.emit(
                daily_app_protocol::events::EVENT_CAPABILITIES_CHANGED,
                json!({"sessionId": session_id}),
            );
            return Err("The user declined plugin tool access.".into());
        }

        if let Err(error) = validate_destination(store, &owner, &call) {
            if let Some(task) = &task_id {
                let _ = store
                    .tasks
                    .rpc(&owner, "tasks.cancel", json!({"taskId": task}));
            }
            let _ = mark_delivered(store, call_id);
            let _ = app.emit(
                daily_app_protocol::events::EVENT_CAPABILITIES_CHANGED,
                json!({"sessionId": session_id}),
            );
            return Err(error);
        }

        if call.tool.effect == PluginToolEffect::Workflow
            && status != "approval"
            && task_id.is_some()
        {
            let _ = mark_delivered(store, call_id);
            let _ = app.emit(
                daily_app_protocol::events::EVENT_CAPABILITIES_CHANGED,
                json!({"sessionId": session_id}),
            );
            return Ok(json!({
                "status": "queued",
                "taskId": task_id,
            }));
        }

        if matches!(
            task_status.as_str(),
            "completed" | "failed" | "cancelled" | "interrupted"
        ) && !(task_status == "interrupted" && call.tool.effect != PluginToolEffect::Read)
        {
            let task = store
                .tasks
                .rpc(&owner, "tasks.get", json!({"taskId": task_id}))?;
            let _ = mark_delivered(store, call_id);
            let _ = app.emit(
                daily_app_protocol::events::EVENT_CAPABILITIES_CHANGED,
                json!({"sessionId": session_id}),
            );
            if task_status == "completed" {
                if task["result"].to_string().len() > crate::limits::MAX_ASYNC_TOOL_RESULT_BYTES {
                    return Err("The tool result is too large. Request a smaller page.".into());
                }
                return Ok(task["result"].clone());
            }
            let error_text = task["error"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Plugin task ended with status '{task_status}'."));
            return Err(error_text);
        }

        tokio::select! {
            _ = closed.wait_for(|value| *value) => {}
            _ = cancelled.wait_for(|value| *value) => {}
            _ = task_notified => {}
            _ = tokio::time::sleep(Duration::from_secs(2)) => {}
        }
    }
}

fn cancel_mcp_call(app: &RuntimeContext, session_id: u64, call_id: &str) -> Result<(), String> {
    app.store.tasks.transaction(|db| {
        let (owner, payload, task): (String, String, Option<String>) = db
            .query_row(
                "SELECT owner,payload,task FROM capability_calls WHERE id=? AND session=?",
                params![call_id, session_id as i64],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(err)?;
        if let Some(task) = task {
            if decode_call(&payload)?.tool.effect != PluginToolEffect::Workflow {
                handle_rpc(db, &owner, "tasks.cancel", json!({"taskId": task}))?;
            }
        }
        db.execute(
            "UPDATE capability_calls SET delivered=1,
                status=CASE WHEN status='approval' THEN 'cancelled' ELSE status END WHERE id=?",
            [call_id],
        )
        .map_err(err)?;
        Ok(())
    })?;
    let _ = app.emit(
        daily_app_protocol::events::EVENT_CAPABILITIES_CHANGED,
        json!({"sessionId": session_id}),
    );
    Ok(())
}

pub(crate) fn get_task_status(
    store: &AgentStore,
    session: u64,
    allowed_plugins: &[String],
    task_id: &str,
) -> Result<Value, String> {
    let mounted = store
        .state
        .lock()
        .map_err(err)?
        .plugins
        .prompt_manifests(allowed_plugins);
    store.tasks.query(|db| {
        let owner: Option<String> = db
            .query_row(
                "SELECT t.plugin_id FROM tasks t WHERE t.id=?1 AND (
                EXISTS(SELECT 1 FROM capability_calls c WHERE c.task=t.id AND c.session=?2)
                OR EXISTS(SELECT 1 FROM worker_messages w WHERE w.task=t.id AND w.parent=?2)
            )",
                params![task_id, session as i64],
                |r| r.get(0),
            )
            .optional()
            .map_err(err)?;
        let owner = owner
            .filter(|owner| mounted.iter().any(|plugin| &plugin.identifier == owner))
            .ok_or("Task is unavailable.")?;
        let task = handle_rpc(db, &owner, "tasks.get", json!({"taskId":task_id}))?;
        if task.to_string().len() > crate::limits::MAX_ASYNC_TOOL_RESULT_BYTES {
            return Err(
                "The task result is too large. Open the plugin workbench for details.".into(),
            );
        }
        Ok(task)
    })
}

pub(crate) fn deliver(app: &RuntimeContext) -> Result<(), String> {
    let results = app.store.tasks.query(|db| {
        let mut query = db.prepare(
            "SELECT c.id,c.session,c.turn,c.owner,c.payload,c.status,c.task,COALESCE(json_extract(t.summary,'$.status'),'')
             FROM capability_calls c LEFT JOIN tasks t ON c.task=t.id
             WHERE c.delivered=0 AND (c.id NOT LIKE 'mcp-%' OR c.id LIKE 'mcp-worker-%')
             ORDER BY c.rowid DESC LIMIT 100"
        ).map_err(err)?;
        let rows = query.query_map([], |r| Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,
            r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,String>(5)?,r.get::<_,Option<String>>(6)?,r.get::<_,String>(7)?))).map_err(err)?;
        rows.collect::<Result<Vec<_>,_>>().map_err(err)
    })?;
    for (id, session, turn, owner, payload, status, task_id, task_status) in results {
        let call = decode_call(&payload)?;
        if !awaiting(&app.store, session as u64, turn as u64, &id) {
            if call.tool.effect == PluginToolEffect::Workflow && task_id.is_some() {
                mark_delivered(&app.store, &id)?;
            }
            continue;
        }
        if CallOrigin::from_call_id(&id) == CallOrigin::McpWorker
            && app
                .store
                .turn_tasks
                .lock()
                .map_err(err)?
                .contains_key(&(session as u64))
        {
            // Wait until the previous ACP child and its permission handles are closed.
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
        } else if call.tool.effect == PluginToolEffect::Workflow && task_id.is_some() {
            (true, json!({"status":"queued","taskId":task_id}))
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
    store.tasks.query(|db| {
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
    let _ = app.emit(
        daily_app_protocol::events::EVENT_CAPABILITIES_CHANGED,
        json!({"sessionId":session_id}),
    );
    Ok(object)
}

pub(crate) fn conversation(store: &AgentStore, input: Value) -> Result<Value, String> {
    let object = validated_ref(store, &input["object"])?;
    let sessions = store.tasks.query(|db| {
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
