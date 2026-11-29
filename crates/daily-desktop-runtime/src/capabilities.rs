use crate::agent::{AgentStore, ResumeRunInput, TurnStatus};
use crate::db::{legacy_table_exists, migrate_from_legacy_sqlite, open_workspace_sqlite};
use crate::fs_utils::sandbox::is_safe_nonempty_relative_path;
use crate::plugins::{PluginContributions, PluginToolContribution, PluginToolEffect};
use crate::runtime::context::RuntimeContext;
use daily_agent_core::{AgentAsyncToolPending, AgentTool, AgentToolExecution, AgentToolResult};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const TASK_KIND: &str = "daily.capability";
const LEGACY_TASKS_DB: &str = ".daily/tasks.sqlite3";
const CAPABILITIES_DB_PATH: &str = ".daily/capabilities.sqlite3";
const SCHEMA_VERSION: i64 = 1;
static NEXT_MCP_CALL_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
pub(crate) struct CapabilityCallRef {
    pub(crate) id: String,
    pub(crate) session: u64,
    pub(crate) turn: u64,
    pub(crate) owner: String,
    pub(crate) status: String,
    pub(crate) task: Option<String>,
    pub(crate) delivered: bool,
}

pub(crate) struct CapabilityStore {
    conn: Mutex<Connection>,
    notify: Arc<tokio::sync::Notify>,
}

impl CapabilityStore {
    pub(crate) fn open(root: &Path) -> Result<Self, String> {
        let mut connection = open_workspace_sqlite(root, CAPABILITIES_DB_PATH, true)?;
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS capability_calls (
               id TEXT PRIMARY KEY, session INTEGER NOT NULL, turn INTEGER NOT NULL,
               owner TEXT NOT NULL, payload TEXT NOT NULL, task TEXT,
               status TEXT NOT NULL, delivered INTEGER NOT NULL DEFAULT 0);
             CREATE INDEX IF NOT EXISTS capability_session ON capability_calls(session, turn);
             CREATE TABLE IF NOT EXISTS capability_focus (
               session INTEGER PRIMARY KEY, object TEXT NOT NULL, after_turn INTEGER NOT NULL, updated INTEGER NOT NULL);",
            )
            .map_err(err)?;

        migrate_from_legacy_sqlite(
            &mut connection,
            root,
            LEGACY_TASKS_DB,
            SCHEMA_VERSION,
            "Capability storage",
            |tx| {
                if legacy_table_exists(tx, "capability_calls")? {
                    tx.execute(
                        "INSERT OR IGNORE INTO main.capability_calls(rowid,id,session,turn,owner,payload,task,status,delivered)
                         SELECT rowid,id,session,turn,owner,payload,task,status,delivered FROM legacy.capability_calls",
                        [],
                    )
                    .map_err(err)?;
                }
                if legacy_table_exists(tx, "capability_focus")? {
                    tx.execute(
                        "INSERT OR IGNORE INTO main.capability_focus(session,object,after_turn,updated)
                         SELECT session,object,after_turn,updated FROM legacy.capability_focus",
                        [],
                    )
                    .map_err(err)?;
                }
                Ok(())
            },
        )?;

        Ok(Self {
            conn: Mutex::new(connection),
            notify: Arc::new(tokio::sync::Notify::new()),
        })
    }

    pub(crate) fn notify_handle(&self) -> Arc<tokio::sync::Notify> {
        self.notify.clone()
    }

    fn query<T>(&self, action: impl FnOnce(&Connection) -> Result<T, String>) -> Result<T, String> {
        let connection = self
            .conn
            .lock()
            .map_err(|_| "Capability storage is unavailable.")?;
        action(&connection)
    }

    fn transaction<T>(
        &self,
        action: impl FnOnce(&Connection) -> Result<T, String>,
    ) -> Result<T, String> {
        let result = {
            let mut connection = self
                .conn
                .lock()
                .map_err(|_| "Capability storage is unavailable.")?;
            let tx = connection.transaction().map_err(err)?;
            let result = action(&tx)?;
            tx.commit().map_err(err)?;
            result
        };
        self.notify.notify_waiters();
        Ok(result)
    }

    pub(crate) fn pending_calls_for_turn(
        &self,
        session: u64,
        turn: u64,
    ) -> Result<Vec<(String, String, Option<String>)>, String> {
        self.query(|db| {
            let mut stmt = db
                .prepare(
                    "SELECT id, status, task FROM capability_calls
                     WHERE session=? AND turn=? AND delivered=0
                     ORDER BY rowid",
                )
                .map_err(err)?;
            let rows = stmt
                .query_map(params![session as i64, turn as i64], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                })
                .map_err(err)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(err)
        })
    }

    pub(crate) fn calls_for_turns(
        &self,
        turns: &[(u64, u64)],
    ) -> Result<Vec<CapabilityCallRef>, String> {
        if turns.is_empty() {
            return Ok(Vec::new());
        }
        let turn_set: BTreeSet<(u64, u64)> = turns.iter().copied().collect();
        let sessions: Vec<i64> = turn_set
            .iter()
            .map(|(session, _)| *session as i64)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        self.query(|db| {
            let mut out = Vec::new();
            for chunk in sessions.chunks(200) {
                let placeholders = vec!["?"; chunk.len()].join(",");
                let sql = format!(
                    "SELECT rowid, id, session, turn, owner, status, task, delivered
                     FROM capability_calls
                     WHERE session IN ({placeholders})
                     ORDER BY rowid DESC"
                );
                let mut stmt = db.prepare(&sql).map_err(err)?;
                let rows = stmt
                    .query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            CapabilityCallRef {
                                id: row.get(1)?,
                                session: row.get::<_, i64>(2)? as u64,
                                turn: row.get::<_, i64>(3)? as u64,
                                owner: row.get(4)?,
                                status: row.get(5)?,
                                task: row.get(6)?,
                                delivered: row.get::<_, i64>(7)? != 0,
                            },
                        ))
                    })
                    .map_err(err)?;
                for row in rows {
                    let (rowid, call) = row.map_err(err)?;
                    if turn_set.contains(&(call.session, call.turn)) {
                        out.push((rowid, call));
                    }
                }
            }
            out.sort_by_key(|left| std::cmp::Reverse(left.0));
            Ok(out.into_iter().map(|(_, call)| call).collect())
        })
    }

    pub(crate) fn has_task_for_session(&self, task_id: &str, session: u64) -> Result<bool, String> {
        self.query(|db| {
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM capability_calls WHERE task=? AND session=?)",
                params![task_id, session as i64],
                |row| row.get(0),
            )
            .map_err(err)
        })
    }
}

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
    let payload: String = store.capabilities.query(|db| {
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

fn submit_bound_capability_task(
    store: &AgentStore,
    id: &str,
    owner: &str,
    task_id: &str,
    call: &Call,
) -> Result<Value, String> {
    store.tasks.submit_with_id(
        owner,
        task_id,
        json!({
            "kind": TASK_KIND,
            "title": call.tool.title,
            "scope": call.target.as_ref().map(|target| &target.id),
            "requestKey": id,
            "input": {"toolId": call.tool.id, "args": call.input, "callId": id}
        }),
    )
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
    let needs_approval = require_approval && call.tool.effect != PluginToolEffect::Read;
    let candidate_task_id = (!needs_approval).then(crate::tasks::allocate_task_id);
    let (should_submit, status, task) = store.capabilities.transaction(|db| {
        let payload = json!(call).to_string();
        let initial_status = if needs_approval { "approval" } else { "queued" };
        let inserted = db
            .execute(
                "INSERT OR IGNORE INTO capability_calls(id,session,turn,owner,payload,task,status) VALUES(?,?,?,?,?,?,?)",
                params![
                    id,
                    session as i64,
                    turn as i64,
                    owner,
                    payload,
                    candidate_task_id.as_deref(),
                    initial_status
                ],
            )
            .map_err(err)?
            == 1;
        let (stored, status, task) = db
            .query_row(
                "SELECT payload,status,task FROM capability_calls WHERE id=?",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .map_err(err)?;
        if stored != payload {
            return Err("This tool call was already bound to different arguments.".into());
        }
        Ok((inserted && !needs_approval, status, task))
    })?;
    if should_submit {
        let task_id = task.as_deref().expect("bound task id for queued call");
        match submit_bound_capability_task(store, id, owner, task_id, call) {
            Ok(snapshot) => Ok(snapshot),
            Err(error) => {
                let _ = store.capabilities.transaction(|db| {
                    db.execute(
                        "DELETE FROM capability_calls WHERE id=? AND task=?",
                        params![id, task_id],
                    )
                    .map(|_| ())
                    .map_err(err)
                });
                Err(error)
            }
        }
    } else {
        Ok(json!({"id": task, "status": status}))
    }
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
        .collect::<BTreeMap<_, _>>();
    let delegated_turns = store.workers.delegated_turns_for_parent(session)?;
    let mut query_sessions: Vec<i64> = delegated_turns
        .keys()
        .map(|(worker_session, _)| *worker_session)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if !query_sessions.contains(&(session as i64)) {
        query_sessions.push(session as i64);
    }

    let mut records = store.capabilities.query(|db| {
        let mut out = Vec::new();
        for chunk in query_sessions.chunks(200) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT rowid, id, session, turn, owner, payload, status, task
                 FROM capability_calls
                 WHERE session IN ({placeholders})
                   AND json_extract(payload,'$.tool.effect')!='read'
                 ORDER BY rowid DESC"
            );
            let mut query = db.prepare(&sql).map_err(err)?;
            let rows = query
                .query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, Option<String>>(7)?,
                    ))
                })
                .map_err(err)?;
            for row in rows {
                let (rowid, id, call_session, call_turn, owner, payload, status, task) =
                    row.map_err(err)?;
                if call_session == session as i64
                    || delegated_turns.contains_key(&(call_session, call_turn))
                {
                    out.push((
                        rowid,
                        id,
                        call_session,
                        call_turn,
                        owner,
                        payload,
                        status,
                        task,
                    ));
                }
            }
        }
        Ok(out)
    })?;
    records.sort_by_key(|left| std::cmp::Reverse(left.0));
    records.truncate(100);

    let task_ids = records
        .iter()
        .filter_map(|(_, _, _, _, _, _, _, task)| task.clone())
        .collect::<Vec<_>>();
    let summaries = store.tasks.summaries_by_ids(&task_ids)?;

    let mut cards = Vec::new();
    for (_, id, call_session, call_turn, owner, payload, status, task_id) in records {
        let call = decode_call(&payload)?;
        let turn_id = if call_session == session as i64 {
            call_turn
        } else {
            *delegated_turns
                .get(&(call_session, call_turn))
                .unwrap_or(&0)
        };
        let delegated = call_session != session as i64;
        let task = task_id
            .as_deref()
            .and_then(|tid| summaries.get(tid))
            .map(|meta| meta.summary.clone())
            .unwrap_or_default();
        let workbench =
            if call.tool.effect == PluginToolEffect::Workflow && task["artifact"].is_null() {
                views
                    .get(&owner)
                    .zip(call.target.as_ref())
                    .map(|(view, object)| {
                        json!({
                            "viewId": view,
                            "target": {"kind": object.kind, "id": object.id},
                            "title": call.tool.title
                        })
                    })
            } else {
                None
            };
        let workflow_input =
            if status == "approval" && call.tool.effect == PluginToolEffect::Workflow {
                call.input
                    .as_object()
                    .cloned()
                    .map(|mut fields| {
                        fields.remove("target");
                        fields
                    })
                    .filter(|fields| !fields.is_empty())
            } else {
                None
            };
        cards.push(json!({
            "id": id,
            "turnId": turn_id,
            "pluginId": owner,
            "title": call.tool.title,
            "target": call.target,
            "delegated": delegated,
            "workflowInput": workflow_input,
            "status": task["status"].as_str().unwrap_or(&status),
            "taskId": task["id"],
            "artifact": task["artifact"],
            "progress": task["progress"],
            "result": task["result"],
            "error": task["error"],
            "workbench": workbench
        }));
    }
    Ok(json!({"runs": cards, "object": last_object(store, session)}))
}

pub(crate) fn cancel_worker_calls(store: &AgentStore, session: u64) -> Result<(), String> {
    store.workers.mark_questions_delivered(session)?;
    let tasks = store.capabilities.transaction(|db| {
        db.execute(
            "UPDATE capability_calls SET status='denied',delivered=1 WHERE session=? AND status='approval'",
            [session as i64],
        )
        .map_err(err)?;
        let mut query = db
            .prepare(
                "SELECT owner,task FROM capability_calls WHERE session=? AND task IS NOT NULL AND delivered=0",
            )
            .map_err(err)?;
        let rows = query
            .query_map([session as i64], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    })?;
    for (owner, task) in tasks {
        store
            .tasks
            .rpc(&owner, "tasks.cancel", json!({"taskId": task}))?;
    }
    Ok(())
}

pub(crate) fn decide(app: &RuntimeContext, input: Value) -> Result<Value, String> {
    let id = input["id"].as_str().ok_or("Select a tool request.")?;
    let accept = input["allow"]
        .as_bool()
        .ok_or("Choose whether to authorize the tool.")?;
    let (session, turn, owner, payload, status) = app.store.capabilities.query(|db| {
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
        let task_id = accept.then(crate::tasks::allocate_task_id);
        app.store.capabilities.transaction(|db| {
            let status = if accept { "queued" } else { "denied" };
            if db
                .execute(
                    "UPDATE capability_calls SET status=?,task=? WHERE id=? AND status='approval'",
                    params![status, task_id.as_deref(), id],
                )
                .map_err(err)?
                != 1
            {
                return Err("The tool authorization was already handled.".into());
            }
            Ok(())
        })?;
        if let Some(task_id) = task_id.as_deref() {
            if let Err(error) = submit_bound_capability_task(&app.store, id, &owner, task_id, &call)
            {
                let _ = app.store.capabilities.transaction(|db| {
                    db.execute(
                        "UPDATE capability_calls SET status='approval',task=NULL WHERE id=? AND task=?",
                        params![id, task_id],
                    )
                    .map(|_| ())
                    .map_err(err)
                });
                return Err(error);
            }
        }
        Ok(Value::Null)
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
    let Some(task_id) = store.workers.task_for_agent_turn(session, turn)? else {
        return Ok(false);
    };
    Ok(store
        .tasks
        .get_summary(&task_id)?
        .and_then(|summary| summary["status"].as_str().map(str::to_owned))
        .is_some_and(|status| {
            matches!(status.as_str(), "running" | "waiting_input" | "interrupted")
        }))
}

pub(crate) fn respond(app: &RuntimeContext, input: Value) -> Result<Value, String> {
    let id = input["id"].as_str().ok_or("Select a tool request.")?;
    let message = input["message"]
        .as_str()
        .filter(|text| !text.trim().is_empty() && text.len() <= 64 * 1024)
        .ok_or("Enter a reply.")?;
    let (session, owner, task): (i64, String, String) = app.store.capabilities.query(|db| {
        db.query_row(
            "SELECT session,owner,task FROM capability_calls WHERE id=?",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(err)
    })?;
    let current = app
        .store
        .tasks
        .rpc(&owner, "tasks.get", json!({"taskId": task}))?;
    if matches!(
        current["result"]["reason"].as_str(),
        Some("external" | "configuration" | "budget" | "project_changed")
    ) {
        return Err("Open the plugin workbench to provide the required files or settings.".into());
    }
    let result = app.store.tasks.rpc(
        &owner,
        "tasks.resume",
        json!({"taskId": task, "input": {"result": message}}),
    )?;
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
    let task_notify = store.tasks.notify_handle();
    let cap_notify = store.capabilities.notify_handle();
    loop {
        let task_notified = task_notify.notified();
        let cap_notified = cap_notify.notified();
        tokio::pin!(task_notified);
        tokio::pin!(cap_notified);
        task_notified.as_mut().enable();
        cap_notified.as_mut().enable();
        if *closed.borrow() || *cancelled.borrow() {
            if CallOrigin::from_call_id(call_id) != CallOrigin::McpWorker {
                cancel_mcp_call(app, session_id, call_id)?;
            }
            return Err("Tool call cancelled.".into());
        }

        let row: Option<(String, String, String, Option<String>)> =
            store.capabilities.query(|db| {
                db.query_row(
                    "SELECT owner,payload,status,task FROM capability_calls WHERE id=? AND session=?",
                    params![call_id, session_id as i64],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()
                .map_err(err)
            })?;

        let Some((owner, payload, status, task_id)) = row else {
            return Err("Capability call record disappeared.".into());
        };
        let task_status = match task_id.as_deref() {
            Some(tid) => store
                .tasks
                .get_summary(tid)?
                .and_then(|summary| summary["status"].as_str().map(str::to_owned))
                .unwrap_or_default(),
            None => String::new(),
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
            _ = cap_notified => {}
            _ = tokio::time::sleep(Duration::from_secs(2)) => {}
        }
    }
}

fn cancel_mcp_call(app: &RuntimeContext, session_id: u64, call_id: &str) -> Result<(), String> {
    let cancel_target = app.store.capabilities.transaction(|db| {
        let (owner, payload, task): (String, String, Option<String>) = db
            .query_row(
                "SELECT owner,payload,task FROM capability_calls WHERE id=? AND session=?",
                params![call_id, session_id as i64],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(err)?;
        let cancel_target = match task {
            Some(task) if decode_call(&payload)?.tool.effect != PluginToolEffect::Workflow => {
                Some((owner, task))
            }
            _ => None,
        };
        db.execute(
            "UPDATE capability_calls SET delivered=1,
                status=CASE WHEN status='approval' THEN 'cancelled' ELSE status END WHERE id=?",
            [call_id],
        )
        .map_err(err)?;
        Ok(cancel_target)
    })?;
    if let Some((owner, task)) = cancel_target {
        app.store
            .tasks
            .rpc(&owner, "tasks.cancel", json!({"taskId": task}))?;
    }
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
    let visible = store.capabilities.has_task_for_session(task_id, session)?
        || store.workers.has_task_for_parent(task_id, session)?;
    if !visible {
        return Err("Task is unavailable.".into());
    }
    let owner = store
        .tasks
        .get_owner(task_id)?
        .filter(|owner| mounted.iter().any(|plugin| &plugin.identifier == owner))
        .ok_or("Task is unavailable.")?;
    let task = store
        .tasks
        .rpc(&owner, "tasks.get", json!({"taskId": task_id}))?;
    if task.to_string().len() > crate::limits::MAX_ASYNC_TOOL_RESULT_BYTES {
        return Err("The task result is too large. Open the plugin workbench for details.".into());
    }
    Ok(task)
}

pub(crate) fn deliver(app: &RuntimeContext) -> Result<(), String> {
    let raw_results = app.store.capabilities.query(|db| {
        let mut query = db
            .prepare(
                "SELECT id,session,turn,owner,payload,status,task
                 FROM capability_calls
                 WHERE delivered=0 AND (id NOT LIKE 'mcp-%' OR id LIKE 'mcp-worker-%')
                 ORDER BY rowid DESC LIMIT 100",
            )
            .map_err(err)?;
        let rows = query
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, Option<String>>(6)?,
                ))
            })
            .map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    })?;
    if raw_results.is_empty() {
        return Ok(());
    }
    let task_ids = raw_results
        .iter()
        .filter_map(|(_, _, _, _, _, _, task)| task.clone())
        .collect::<Vec<_>>();
    let summaries = app.store.tasks.summaries_by_ids(&task_ids)?;

    for (id, session, turn, owner, payload, status, task_id) in raw_results {
        let task_status = task_id
            .as_deref()
            .and_then(|tid| summaries.get(tid))
            .map(|meta| meta.status.as_str())
            .unwrap_or("");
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
            task_status,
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
    store.capabilities.transaction(|db| {
        db.execute(
            "UPDATE capability_calls SET delivered=0 WHERE id=? AND session=? AND turn=?",
            params![id, session as i64, turn as i64],
        )
        .map(|count| count == 1)
        .map_err(err)
    })
}

fn mark_delivered(store: &AgentStore, id: &str) -> Result<(), String> {
    store.capabilities.transaction(|db| {
        db.execute("UPDATE capability_calls SET delivered=1 WHERE id=?", [id])
            .map(|_| ())
            .map_err(err)
    })
}

pub(crate) fn last_object(store: &AgentStore, session: u64) -> Option<ObjectRef> {
    let (focus, candidates) = store
        .capabilities
        .query(|db| {
            let focus: Option<(String, i64)> = db
                .query_row(
                    "SELECT object,after_turn FROM capability_focus WHERE session=?",
                    [session as i64],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(err)?;
            let after_turn = focus.as_ref().map_or(0, |(_, turn)| *turn);
            let mut stmt = db
                .prepare(
                    "SELECT owner, task FROM capability_calls
                     WHERE session=? AND turn>? AND task IS NOT NULL
                       AND json_extract(payload,'$.tool.effect') IN ('write','proposal')
                     ORDER BY turn DESC, rowid DESC LIMIT 100",
                )
                .map_err(err)?;
            let rows = stmt
                .query_map(params![session as i64, after_turn], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(err)?;
            let candidates = rows.collect::<Result<Vec<_>, _>>().map_err(err)?;
            Ok((focus, candidates))
        })
        .ok()?;
    if !candidates.is_empty() {
        let task_ids = candidates
            .iter()
            .map(|(_, task)| task.clone())
            .collect::<Vec<_>>();
        if let Ok(summaries) = store.tasks.summaries_by_ids(&task_ids) {
            for (owner, task_id) in candidates {
                if let Some(target) = summaries
                    .get(&task_id)
                    .and_then(|meta| meta.summary.pointer("/artifact/target"))
                    .filter(|target| !target.is_null() && target["kind"] != "proposal")
                {
                    let mut reference = target.clone();
                    reference["pluginId"] = json!(owner);
                    if let Ok(parsed) = serde_json::from_value(reference) {
                        return Some(parsed);
                    }
                }
            }
        }
    }
    focus
        .and_then(|(object, _)| serde_json::from_str::<Option<ObjectRef>>(&object).ok())
        .flatten()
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
    let object = store.capabilities.transaction(|db| {
        db.execute(
            "INSERT INTO capability_focus VALUES(?,?,?,?) ON CONFLICT(session) DO UPDATE SET object=excluded.object,after_turn=excluded.after_turn,updated=excluded.updated",
            params![
                session_id as i64,
                json!(object).to_string(),
                after as i64,
                crate::util::unix_timestamp() as i64
            ],
        )
        .map_err(err)?;
        Ok(json!(object))
    })?;
    let _ = app.emit(
        daily_app_protocol::events::EVENT_CAPABILITIES_CHANGED,
        json!({"sessionId": session_id}),
    );
    Ok(object)
}

pub(crate) fn conversation(store: &AgentStore, input: Value) -> Result<Value, String> {
    let object = validated_ref(store, &input["object"])?;
    let object_json = json!(object).to_string();
    let artifact_tasks =
        store
            .tasks
            .artifact_matches(&object.plugin_id, &object.kind, &object.id)?;
    let task_ids = artifact_tasks.keys().cloned().collect::<Vec<_>>();
    let mut touched_sessions: Vec<(i64, i64)> = store.capabilities.query(|db| {
        let mut results = Vec::new();
        let mut focus_stmt = db
            .prepare("SELECT session, updated FROM capability_focus WHERE object=?")
            .map_err(err)?;
        let focus_rows = focus_stmt
            .query_map([&object_json], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
            })
            .map_err(err)?;
        for row in focus_rows {
            results.push(row.map_err(err)?);
        }
        for chunk in task_ids.chunks(200) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT session, task FROM capability_calls WHERE owner=? AND task IN ({placeholders})"
            );
            let mut stmt = db.prepare(&sql).map_err(err)?;
            let mut bind_params: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(1 + chunk.len());
            bind_params.push(&object.plugin_id);
            for tid in chunk {
                bind_params.push(tid);
            }
            let rows = stmt
                .query_map(bind_params.as_slice(), |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(err)?;
            for row in rows {
                let (session, task_id) = row.map_err(err)?;
                let touched = artifact_tasks.get(&task_id).copied().unwrap_or(0);
                results.push((session, touched));
            }
        }
        Ok(results)
    })?;
    touched_sessions.sort_by_key(|left| std::cmp::Reverse(left.1));
    touched_sessions.truncate(30);
    let sessions: Vec<i64> = touched_sessions
        .into_iter()
        .map(|(session, _)| session)
        .collect();
    let state = store.state.lock().map_err(err)?;
    let session = input["sourceSessionId"]
        .as_u64()
        .into_iter()
        .chain(sessions.into_iter().map(|id| id as u64))
        .find(|id| state.session(*id).is_some());
    Ok(json!(session))
}
