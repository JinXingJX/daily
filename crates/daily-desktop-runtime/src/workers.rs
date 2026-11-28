//! Workspace routing. A worker conversation owns its transcript; the task queue owns attempts.
use crate::agent::sdk::{AgentTool, AgentToolExecution, AgentToolResult};
use crate::agent::{AgentStore, RunSessionTurnInput};
use crate::capabilities::ObjectRef;
use crate::plugins::rpc::{agent, agent_session};
use crate::runtime::context::RuntimeContext;
use crate::tasks::handle_rpc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, time::Duration};

pub(crate) const CUSTOM: &str = "daily.configured";
const KIND: &str = "daily.worker.message";
pub(crate) const AGENT_KIND: &str = "daily.agent.worker";
const PLUGIN_AGENT_ROLE: &str = "agent";

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Target {
    id: String,
    title: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct WorkerRole {
    id: String,
    name: String,
    description: String,
    targets: Vec<Target>,
}

fn optional_text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v[key].as_str().map(str::trim).filter(|s| !s.is_empty())
}
fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str, String> {
    optional_text(v, key).ok_or_else(|| format!("Missing {key}."))
}
fn err(e: impl ToString) -> String {
    e.to_string()
}
pub(crate) fn register(store: &AgentStore, owner: &str, payload: Value) -> Result<Value, String> {
    if owner == CUSTOM {
        return Err("Reserved worker identity.".into());
    }
    let roles: Vec<WorkerRole> = serde_json::from_value(payload).map_err(err)?;
    if roles.len() > 64
        || roles.iter().any(|r| {
            r.id.is_empty()
                || r.id.len() > 80
                || !r.id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                || r.name.is_empty()
                || r.targets.len() > 2000
                || r.targets
                    .iter()
                    .any(|t| t.id.is_empty() || t.id.len() > 256)
        })
    {
        return Err("Invalid worker catalog.".into());
    }
    store
        .worker_catalog
        .lock()
        .map_err(err)?
        .insert(owner.into(), roles);
    Ok(Value::Null)
}
fn catalog(store: &AgentStore) -> Result<BTreeMap<String, Vec<WorkerRole>>, String> {
    let state = store.state.lock().map_err(err)?;
    let mut roles = store.worker_catalog.lock().map_err(err)?.clone();
    roles.retain(|owner, _| {
        state
            .plugins
            .manifest_for(owner)
            .is_ok_and(|p| p.enabled && !has_managed_worker(&p))
    });
    for plugin in state
        .plugins
        .installed_manifests()
        .into_iter()
        .filter(|plugin| plugin.enabled && has_managed_worker(plugin))
    {
        let details = plugin
            .contributes
            .tools()
            .iter()
            .map(|tool| tool.title.as_str())
            .chain(
                plugin
                    .contributes
                    .skills()
                    .iter()
                    .map(|skill| skill.name.as_str()),
            )
            .take(20)
            .collect::<Vec<_>>()
            .join(", ");
        roles.insert(
            plugin.identifier,
            vec![WorkerRole {
                id: PLUGIN_AGENT_ROLE.into(),
                name: plugin.name,
                description: format!("{} Capabilities: {details}", plugin.description),
                targets: Vec::new(),
            }],
        );
    }
    roles.insert(
        CUSTOM.into(),
        state
            .agent_apps
            .iter()
            .filter(|a| a.id != 1)
            .map(|a| WorkerRole {
                id: a.id.to_string(),
                name: a.name.clone(),
                description: a.system_prompt.chars().take(400).collect(),
                targets: vec![],
            })
            .collect(),
    );
    Ok(roles)
}

fn has_managed_worker(plugin: &crate::plugins::PluginManifestView) -> bool {
    !plugin.contributes.tools().is_empty() || !plugin.contributes.skills().is_empty()
}
pub(crate) fn directory(store: &AgentStore) -> Result<Value, String> {
    Ok(json!(catalog(store)?))
}
fn authorize(store: &AgentStore, owner: &str) -> Result<(), String> {
    if owner == CUSTOM
        || store
            .state
            .lock()
            .map_err(err)?
            .plugins
            .manifest_for(owner)
            .is_ok_and(|p| p.enabled)
    {
        Ok(())
    } else {
        Err("Plugin is unavailable.".into())
    }
}

fn role_for(store: &AgentStore, owner: &str, role: &str) -> Result<WorkerRole, String> {
    catalog(store)?
        .remove(owner)
        .and_then(|roles| roles.into_iter().find(|r| r.id == role))
        .ok_or("Worker is unavailable.".into())
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkerRuntimeOverride {
    harness_id: String,
    model: String,
    auth_config_id: Option<String>,
    thought_level: Option<String>,
}

pub(crate) fn set_runtime(store: &AgentStore, input: Value) -> Result<Value, String> {
    let owner = text(&input, "owner")?;
    role_for(store, owner, PLUGIN_AGENT_ROLE)?;
    if input["runtime"].is_null() {
        store.tasks.transaction(|db| {
            db.execute("DELETE FROM worker_runtime WHERE owner=?", [owner])
                .map(|_| Value::Null)
                .map_err(err)
        })
    } else {
        let runtime: WorkerRuntimeOverride =
            serde_json::from_value(input["runtime"].clone()).map_err(err)?;
        let state = store.state.lock().map_err(err)?;
        let mut profile = state
            .agent_apps
            .iter()
            .find(|agent| agent.id == 1)
            .cloned()
            .ok_or("The workspace Router is unavailable.")?;
        apply_runtime_override(&state, &runtime, &mut profile)?;
        drop(state);
        let value = serde_json::to_string(&runtime).map_err(err)?;
        store.tasks.transaction(|db| db.execute(
            "INSERT INTO worker_runtime(owner,config) VALUES(?,?) ON CONFLICT(owner) DO UPDATE SET config=excluded.config",
            params![owner, value],
        ).map(|_| Value::Null).map_err(err))
    }
}

pub(crate) fn get_runtime(store: &AgentStore, input: Value) -> Result<Value, String> {
    let owner = text(&input, "owner")?;
    role_for(store, owner, PLUGIN_AGENT_ROLE)?;
    store.tasks.query(|db| {
        db.query_row(
            "SELECT config FROM worker_runtime WHERE owner=?",
            [owner],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(err)?
        .map_or(Ok(Value::Null), |value| {
            serde_json::from_str(&value).map_err(err)
        })
    })
}

fn apply_runtime_override(
    state: &crate::state::AppState,
    runtime: &WorkerRuntimeOverride,
    profile: &mut crate::agent::AgentAppConfig,
) -> Result<(), String> {
    let harness = state
        .settings
        .effective
        .harnesses
        .iter()
        .find(|h| h.id == runtime.harness_id)
        .ok_or("The Worker harness is unavailable.")?;
    if runtime.model.trim().is_empty()
        || runtime.model.len() > 512
        || runtime
            .thought_level
            .as_ref()
            .is_some_and(|level| level.len() > 128)
    {
        return Err("Select a valid Worker model and thinking level.".into());
    }
    profile.harness_id = harness.id.clone();
    profile.harness_kind = harness.kind;
    profile.model = runtime.model.clone();
    profile.thought_level = runtime
        .thought_level
        .clone()
        .or_else(|| harness.default_thought_level.clone());
    if !harness.kind.is_acp() {
        let id = runtime
            .auth_config_id
            .as_deref()
            .unwrap_or(&state.model_config.auth_config_id);
        if !state
            .model_config
            .auth_configs
            .iter()
            .any(|auth| auth.id == id)
        {
            return Err("The Worker model provider is unavailable.".into());
        }
        profile.auth_config_id = id.into();
    }
    Ok(())
}

fn worker_profile(
    store: &AgentStore,
    owner: &str,
    role: &WorkerRole,
    parent: Option<u64>,
) -> Result<crate::agent::AgentAppConfig, String> {
    let runtime = store
        .tasks
        .query(|db| {
            db.query_row(
                "SELECT config FROM worker_runtime WHERE owner=?",
                [owner],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(err)
        })?
        .map(|value| serde_json::from_str::<WorkerRuntimeOverride>(&value).map_err(err))
        .transpose()?;
    let state = store.state.lock().map_err(err)?;
    if owner == CUSTOM {
        return state
            .agent_apps
            .iter()
            .find(|agent| agent.id.to_string() == role.id)
            .cloned()
            .ok_or_else(|| "Worker no longer exists.".into());
    }
    let mut profile = state
        .agent_apps
        .iter()
        .find(|agent| agent.id == 1)
        .cloned()
        .ok_or("The workspace Router is unavailable.")?;
    if let Some(session) = parent.and_then(|id| state.session(id)) {
        crate::agent::turn::start::apply_session_profile(&state, session, &mut profile);
    } else if let Some(harness) = state
        .settings
        .effective
        .harnesses
        .iter()
        .find(|harness| harness.id == state.settings.effective.default_harness_id)
    {
        profile.harness_id = harness.id.clone();
        profile.harness_kind = harness.kind;
        profile.model = if harness.kind.is_acp() {
            harness.default_model.clone()
        } else {
            state.model_config.model.clone()
        };
        profile.auth_config_id = state.model_config.auth_config_id.clone();
        profile.thought_level = harness.default_thought_level.clone();
    }
    if let Some(runtime) = runtime {
        apply_runtime_override(&state, &runtime, &mut profile)?;
    }
    profile.name = role.name.clone();
    profile.system_prompt = format!("Complete the assigned work for the {} plugin.", role.name);
    profile.mounted_plugin_ids = vec![owner.into()];
    profile.permission_mode = crate::harness::HarnessPermissionMode::Supervised;
    profile.on_start_hook = Default::default();
    profile.on_finish_hook = Default::default();
    Ok(profile)
}
fn ensure_thread(
    db: &Connection,
    store: &AgentStore,
    owner: &str,
    role: &str,
    scope: &str,
    title: &str,
    parent: Option<u64>,
) -> Result<String, String> {
    let old = db
        .query_row(
            "SELECT w.session FROM worker_threads w
         WHERE w.owner=?1 AND w.role=?2 AND w.scope=?3
           AND NOT EXISTS (SELECT 1 FROM worker_manual_threads direct WHERE direct.session=w.session)
           AND NOT EXISTS (
             SELECT 1 FROM worker_messages m WHERE m.session=w.session AND m.parent IS NOT ?4
           )
         ORDER BY w.rowid DESC LIMIT 1",
            params![owner, role, scope, parent.map(|n| n as i64)],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(err)?;
    if let Some(id) = old {
        let exists = agent::with_sessions(store, owner, |sessions, _| {
            Ok(sessions
                .list(Some(scope))?
                .iter()
                .any(|session| session.id == id))
        })?;
        if exists {
            return Ok(id);
        }
        db.execute("DELETE FROM worker_threads WHERE session=?", [&id])
            .map_err(err)?;
    }
    create_thread(db, store, owner, role, scope, title)
}
fn create_thread(
    db: &Connection,
    store: &AgentStore,
    owner: &str,
    role: &str,
    scope: &str,
    title: &str,
) -> Result<String, String> {
    let session = agent_session::plugin_agent_session_create(
        store,
        owner,
        json!({"scope":scope,"title":title}),
    )?;
    let id = text(&session["session"], "id")?;
    db.execute(
        "INSERT INTO worker_threads VALUES(?,?,?,?)",
        params![id, owner, role, scope],
    )
    .map_err(err)?;
    Ok(id.into())
}
fn target(
    role: &WorkerRole,
    scope: Option<&str>,
    owner: &str,
    plugin_agent: bool,
) -> Result<(String, String), String> {
    if owner == CUSTOM {
        return Ok((role.id.clone(), role.name.clone()));
    }
    if plugin_agent {
        let scope = scope.unwrap_or("workspace");
        if scope.len() > 256 {
            return Err("Worker reference too long.".into());
        }
        return Ok((scope.into(), role.name.clone()));
    }
    let selected = match scope {
        Some(id) => role.targets.iter().find(|t| t.id == id),
        None if role.targets.len() == 1 => role.targets.first(),
        None => None,
    }
    .ok_or_else(|| format!("Select a target for {}. First choices: {}. Call find_workers with objectQuery to narrow the search.", role.name, json!(role.targets.iter().take(20).collect::<Vec<_>>())))?;
    Ok((
        selected.id.clone(),
        format!("{} · {}", selected.title, role.name),
    ))
}
pub(crate) fn plugin_thread(store: &AgentStore, owner: &str, p: Value) -> Result<Value, String> {
    let role_id = text(&p, "role")?;
    let scope = text(&p, "scope")?.to_owned();
    if scope.len() > 256 || role_id.len() > 80 {
        return Err("Worker reference too long.".into());
    }
    let role = role_for(store, owner, role_id).unwrap_or_else(|_| WorkerRole {
        id: role_id.into(),
        name: role_id.into(),
        description: String::new(),
        targets: vec![],
    });
    let title = format!(
        "{} · {}",
        role.targets
            .iter()
            .find(|t| t.id == scope)
            .map(|t| t.title.as_str())
            .unwrap_or(&scope),
        role.name
    );
    store
        .tasks
        .transaction(|db| ensure_thread(db, store, owner, &role.id, &scope, &title, None))
        .map(|id| json!(id))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenViewThreadInput {
    object: ObjectRef,
    source_session_id: Option<u64>,
}

fn validate_worker_object(object: &ObjectRef, owner: &str) -> Result<(), String> {
    if object.plugin_id != owner
        || object.kind.trim().is_empty()
        || object.id.trim().is_empty()
        || object.kind.len() > 128
        || object.id.len() > 256
    {
        return Err("Worker object does not belong to the selected plugin.".into());
    }
    Ok(())
}

pub(crate) fn open_view_thread(store: &AgentStore, input: Value) -> Result<Value, String> {
    let input: OpenViewThreadInput = serde_json::from_value(input).map_err(err)?;
    let object = input.object;
    let owner = &object.plugin_id;
    validate_worker_object(&object, owner)?;
    let role = role_for(store, owner, PLUGIN_AGENT_ROLE)?;
    let source = input
        .source_session_id
        .filter(|id| {
            store.state.lock().is_ok_and(|state| {
                state
                    .session(*id)
                    .is_some_and(|session| session.worker_binding.is_none())
            })
        })
        .unwrap_or(0) as i64;
    let object_json = serde_json::to_string(&object).map_err(err)?;
    let id =
        store.tasks.transaction(|db| {
            let existing = db.query_row(
            "SELECT session FROM worker_view_threads WHERE owner=? AND object=? AND source=?",
            params![owner, object_json, source],
            |row| row.get::<_, String>(0),
        ).optional().map_err(err)?;
            if let Some(id) = existing {
                if agent::with_sessions(store, owner, |sessions, _| {
                    Ok(sessions
                        .list(Some(&object.id))?
                        .iter()
                        .any(|session| session.id == id))
                })? {
                    return Ok(id);
                }
                db.execute("DELETE FROM worker_view_threads WHERE session=?", [&id])
                    .map_err(err)?;
                db.execute("DELETE FROM worker_threads WHERE session=?", [&id])
                    .map_err(err)?;
            }
            let title = format!("{} · {}", role.name, object.id);
            let id = create_thread(db, store, owner, &role.id, &object.id, &title)?;
            db.execute("INSERT INTO worker_manual_threads VALUES(?)", [&id])
                .map_err(err)?;
            db.execute(
                "INSERT INTO worker_view_threads VALUES(?,?,?,?)",
                params![id, owner, object_json, source],
            )
            .map_err(err)?;
            Ok(id)
        })?;
    Ok(json!({"sessionId":id}))
}

fn view_thread_context(
    store: &AgentStore,
    thread: &str,
    owner: &str,
) -> Result<Option<(ObjectRef, Option<u64>)>, String> {
    store.tasks.query(|db| {
        db.query_row(
            "SELECT object,source FROM worker_view_threads WHERE session=? AND owner=?",
            params![thread, owner],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()
        .map_err(err)?
        .map(|(object, source)| {
            Ok((
                serde_json::from_str(&object).map_err(err)?,
                (source > 0).then_some(source as u64),
            ))
        })
        .transpose()
    })
}

pub(crate) fn plugin_send(store: &AgentStore, owner: &str, mut p: Value) -> Result<Value, String> {
    p.as_object_mut()
        .ok_or("Worker request must be an object.")?
        .insert("owner".into(), json!(owner));
    send(store, None, p)
}
pub(crate) fn send(store: &AgentStore, parent: Option<u64>, p: Value) -> Result<Value, String> {
    let owner = text(&p, "owner")?;
    authorize(store, owner)?;
    let message = text(&p, "message")?;
    if message.len() > 64 * 1024 {
        return Err("Worker message is too long.".into());
    }
    let existing = p["sessionId"].as_str();
    let saved_role = if let Some(id) = existing {
        store.tasks.query(|db| {
            db.query_row(
                "SELECT role FROM worker_threads WHERE session=? AND owner=?",
                params![id, owner],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(err)
        })?
    } else {
        None
    };
    let role_id = saved_role
        .as_deref()
        .or(p["role"].as_str())
        .ok_or("Select a worker role.")?;
    let role = role_for(store, owner, role_id).or_else(|error| {
        // A migrated plugin still handles its durable legacy threads.
        if saved_role.is_some()
            && store
                .state
                .lock()
                .map_err(err)?
                .plugins
                .manifest_for(owner)
                .is_ok_and(|plugin| has_managed_worker(&plugin))
        {
            return Ok(WorkerRole {
                id: role_id.into(),
                name: role_id.into(),
                description: String::new(),
                targets: Vec::new(),
            });
        }
        Err(error)
    })?;
    let plugin_agent = owner != CUSTOM
        && role.id == PLUGIN_AGENT_ROLE
        && store
            .state
            .lock()
            .map_err(err)?
            .plugins
            .manifest_for(owner)
            .is_ok_and(|plugin| has_managed_worker(&plugin));
    let view_context = existing
        .map(|id| view_thread_context(store, id, owner))
        .transpose()?
        .flatten();
    let (scope, title) = if let Some(id) = existing {
        let record =
            agent_session::plugin_agent_session_get(store, owner, json!({"sessionId":id}))?;
        if let Some(parent) = parent {
            let linked = store.tasks.query(|db| {
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM worker_messages WHERE session=? AND parent=?)",
                    params![id, parent as i64],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(err)
            })?;
            if !linked {
                return Err("Worker session belongs to another conversation.".into());
            }
        }
        (
            record["session"]["scope"]
                .as_str()
                .unwrap_or("")
                .to_string(),
            record["session"]["title"]
                .as_str()
                .unwrap_or(&role.name)
                .to_string(),
        )
    } else {
        let mut scope = optional_text(&p, "scope").map(str::to_owned);
        if scope.is_none() && owner != CUSTOM {
            if let Some(parent) = parent {
                let scopes = store.tasks.query(|db| {
                    let mut q = db.prepare(
                        "SELECT DISTINCT w.scope FROM worker_threads w JOIN worker_messages m ON m.session=w.session
                         WHERE m.parent=? AND w.owner=? AND w.role=? LIMIT 2",
                    ).map_err(err)?;
                    let rows = q.query_map(params![parent as i64,owner,role.id],|row|row.get::<_,String>(0)).map_err(err)?;
                    rows.collect::<Result<Vec<_>,_>>().map_err(err)
                })?;
                if let [bound] = scopes.as_slice() {
                    if role.targets.iter().any(|item| &item.id == bound) {
                        scope = Some(bound.clone());
                    }
                }
            }
        }
        target(&role, scope.as_deref(), owner, plugin_agent)?
    };
    let delegate = p["delegateId"].as_str();
    if let Some(delegate) = delegate {
        let id = existing.ok_or("Session agent requires an existing session.")?;
        let record =
            agent_session::plugin_agent_session_get(store, owner, json!({"sessionId":id}))?;
        if !record["session"]["agentTools"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|a| a["id"] == delegate)
        {
            return Err("Unknown agent for this conversation.".into());
        }
    }
    let key = p["requestKey"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| crate::util::unique_stamp().to_string());
    if key.is_empty() || key.len() > 256 {
        return Err("Invalid worker request key.".into());
    }
    let fresh = p["fresh"].as_bool().unwrap_or(false);
    let legacy = if let Some(id) = existing {
        store.tasks.query(|db| {
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM worker_messages m JOIN tasks t ON t.id=m.task
             WHERE m.session=? AND json_extract(t.summary,'$.kind')=?)",
                params![id, KIND],
                |row| row.get::<_, bool>(0),
            )
            .map_err(err)
        })?
    } else {
        false
    };
    let managed = delegate.is_none() && !legacy && (owner == CUSTOM || plugin_agent);
    let profile = if managed {
        let previous = store
            .state
            .lock()
            .map_err(err)?
            .sessions
            .iter()
            .filter_map(|session| session.worker_binding.as_ref())
            .find(|binding| Some(binding.thread_id.as_str()) == existing)
            .map(|binding| binding.profile.clone());
        Some(match previous {
            Some(profile) => profile,
            None => worker_profile(
                store,
                owner,
                &role,
                parent.or_else(|| view_context.as_ref().and_then(|(_, source)| *source)),
            )?,
        })
    } else {
        None
    };
    let plugin_version = if managed && owner != CUSTOM {
        Some(
            store
                .state
                .lock()
                .map_err(err)?
                .plugins
                .manifest_for(owner)?
                .version,
        )
    } else {
        None
    };
    let requested_object: Option<ObjectRef> =
        serde_json::from_value(p["object"].clone()).map_err(err)?;
    let bound_object = view_context.map(|(object, _)| object);
    if let Some(object) = &requested_object {
        validate_worker_object(object, owner)?;
        if !managed || bound_object.as_ref().is_some_and(|bound| bound != object) {
            return Err("Worker object does not belong to the selected plugin.".into());
        }
    }
    let object = requested_object.or(bound_object);
    let mut request = json!({"parent":parent,"originTurn":p["originTurn"],"session":existing,"role":role.id,"scope":scope,"message":message,"delegate":delegate,"fresh":fresh});
    if let Some(object) = &object {
        request["object"] = json!(object);
    }
    let request = request.to_string();
    store.tasks.transaction(|db|{
        let previous = db.query_row(
            "SELECT request,session,task FROM worker_requests WHERE owner=? AND key=?",
            params![owner,key],
            |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)),
        ).optional().map_err(err)?;
        if let Some((original, session, task))=previous {
            if original != request { return Err("Worker request key was already used.".into()); }
            let task_owner: String = db.query_row("SELECT plugin_id FROM tasks WHERE id=?", [&task], |row| row.get(0)).map_err(err)?;
            let snapshot=handle_rpc(db,&task_owner,"tasks.get",json!({"taskId":task}))?;
            return Ok(json!({"sessionId":session,"task":snapshot}));
        }

        let session = match existing {
            Some(id)=>id.to_owned(),
            None if fresh=>{
                let id=create_thread(db,store,owner,&role.id,&scope,&title)?;
                db.execute("INSERT INTO worker_manual_threads VALUES(?)",[&id]).map_err(err)?;
                id
            }
            None=>ensure_thread(db,store,owner,&role.id,&scope,&title,parent)?,
        };
        db.execute("INSERT OR IGNORE INTO worker_threads VALUES(?,?,?,?)",params![session,owner,role.id,scope]).map_err(err)?;
        let waiting=db.query_row(
            "SELECT t.id FROM worker_messages m JOIN tasks t ON t.id=m.task
             WHERE m.session=? AND json_extract(t.summary,'$.status')='waiting_input' AND t.plugin_id=? AND json_extract(t.summary,'$.kind')=? LIMIT 1",
            params![session, owner, KIND],|r|r.get::<_,String>(0),
        ).optional().map_err(err)?;
        let question = db.query_row(
            "SELECT q.id,w.id FROM worker_questions q JOIN worker_agent_turns a ON a.session=q.session AND a.turn=q.turn
             JOIN worker_messages m ON m.rowid=a.message JOIN tasks w ON w.id=m.task
             WHERE m.session=? AND q.answer IS NULL AND q.delivered=0
             AND json_extract(w.summary,'$.status') IN ('running','waiting_input','interrupted') LIMIT 1",
            [&session], |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?)),
        ).optional().map_err(err)?;
        let task = if let Some((question, task)) = question {
            db.execute("UPDATE worker_questions SET answer=? WHERE id=?", params![message, question]).map_err(err)?;
            handle_rpc(db, CUSTOM, "tasks.get", json!({"taskId":task}))?
        } else if let Some(task)=waiting {
            {
                let detail = handle_rpc(db,owner,"tasks.get",json!({"taskId":task}))?;
                if matches!(detail["result"]["reason"].as_str(),Some("external"|"budget"|"configuration"|"project_changed")){
                    return Err("Open the plugin workbench to provide the required files or settings.".into());
                }
                handle_rpc(db,owner,"tasks.resume",json!({"taskId":task,"input":{"result":message}}))?
            }
        } else {
            let task_owner = if managed { CUSTOM } else { owner };
            let kind = if managed { AGENT_KIND } else { KIND };
            let task=handle_rpc(db,task_owner,"tasks.submit",json!({
                "kind":kind,"title":role.name,"scope":scope,"requestKey":if managed { format!("{owner}:{key}") } else { key.clone() },
                "input":{"role":role.id,"delegateId":delegate,"message":message,"sessionId":session,"scope":scope,"owner":owner,"profile":profile,"object":object,"pluginVersion":plugin_version},
            }))?;
            let origin=parent.map(|n|n as i64).or(db.query_row(
                "SELECT parent FROM worker_messages WHERE session=? AND parent IS NOT NULL ORDER BY rowid DESC LIMIT 1",
                [&session],|r|r.get(0),
            ).optional().map_err(err)?);
            let origin_turn = parent.and(p["originTurn"].as_u64()).map(|id|id as i64);
            db.execute(
                "INSERT OR IGNORE INTO worker_messages(task,session,parent,origin_turn) VALUES(?,?,?,?)",
                params![text(&task,"id")?,session,origin,origin_turn],
            ).map_err(err)?;
            task
        };
        db.execute("INSERT INTO worker_requests VALUES(?,?,?,?,?)",params![owner,key,request,session,text(&task,"id")?]).map_err(err)?;
        Ok(json!({"sessionId":session,"task":task}))
    })
}
/// Submit the plugin's original domain task while indexing it in the shared conversation.
pub(crate) fn submit_plugin_task(
    store: &AgentStore,
    owner: &str,
    mut payload: Value,
) -> Result<Value, String> {
    let route = payload["worker"].clone();
    let id = if let Some(id) = route["sessionId"].as_str() {
        agent_session::plugin_agent_session_get(store, owner, json!({"sessionId":id}))?;
        id.to_string()
    } else {
        plugin_thread(store, owner, route.clone())?
            .as_str()
            .ok_or("Missing worker thread.")?
            .into()
    };
    let role = text(&route, "role")?;
    let scope = text(&route, "scope")?;
    let message = text(&route, "message")?;
    payload["input"]["sessionId"] = json!(id);
    payload["input"]["workerMessage"] = json!(message);
    store.tasks.transaction(|db|{
        let task=handle_rpc(db,owner,"tasks.submit",payload)?;
        db.execute("INSERT OR IGNORE INTO worker_threads VALUES(?,?,?,?)",params![id,owner,role,scope]).map_err(err)?;
        db.execute("INSERT OR IGNORE INTO worker_messages(task,session,parent) VALUES(?,?,(SELECT parent FROM worker_messages WHERE session=? AND parent IS NOT NULL ORDER BY rowid DESC LIMIT 1))",params![text(&task,"id")?,id,id]).map_err(err)?;
        Ok(task)
    })
}

fn runs(
    store: &AgentStore,
    parent: Option<u64>,
    session: Option<&str>,
) -> Result<Vec<Value>, String> {
    let session_limit = session;
    store.tasks.query(|db|{
        let mut q=db.prepare("SELECT w.owner,w.role,w.session,m.parent,t.summary,COALESCE(json_extract(t.data,'$.input.message'),json_extract(t.data,'$.input.workerMessage'),t.id) FROM worker_messages m JOIN tasks t ON t.id=m.task JOIN worker_threads w ON w.session=m.session WHERE (?1 IS NULL OR m.parent=?1) AND (?2 IS NULL OR w.session=?2) ORDER BY m.rowid DESC LIMIT 30").map_err(err)?;
        let rows=q.query_map(params![parent.map(|n|n as i64),session],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,Option<i64>>(3)?,r.get::<_,String>(4)?,r.get::<_,String>(5)?))).map_err(err)?;
        rows.map(|row|{let(owner,role,session,parent,snapshot,message)=row.map_err(err)?;let mut task:Value=serde_json::from_str(&snapshot).map_err(err)?;
            if session_limit.is_none() {
                task=json!({"id":task["id"],"status":task["status"],"title":task["title"],"step":task["progress"]["message"],"error":task["error"],"artifact":task["artifact"]});
            }
            Ok(json!({"owner":owner,"role":role,"sessionId":session,"parent":parent,"task":task,"message":message.chars().take(400).collect::<String>()}))}).collect()
    })
}
pub(crate) fn threads(store: &AgentStore) -> Result<Value, String> {
    let mut result = Vec::new();
    let mut owners: Vec<String> = store
        .state
        .lock()
        .map_err(err)?
        .plugins
        .installed_manifests()
        .into_iter()
        .filter(|p| p.enabled && !p.built_in)
        .map(|p| p.identifier)
        .collect();
    owners.push(CUSTOM.into());
    let links=store.tasks.query(|db|{
        let mut q=db.prepare("SELECT w.session,w.role,m.parent,json_extract(t.summary,'$.status'),t.id,json_extract(t.summary,'$.progress.message'),json_extract(t.summary,'$.artifact') FROM worker_threads w LEFT JOIN worker_messages m ON m.rowid=(SELECT last.rowid FROM worker_messages last JOIN tasks current ON current.id=last.task
            WHERE last.session=w.session ORDER BY CASE json_extract(current.summary,'$.status')
              WHEN 'waiting_input' THEN 0 WHEN 'running' THEN 1 WHEN 'cancelling' THEN 1 WHEN 'queued' THEN 2 ELSE 3 END,
              last.rowid DESC LIMIT 1) LEFT JOIN tasks t ON t.id=m.task").map_err(err)?;
        let rows=q.query_map([],|r|{
            let session:String=r.get(0)?;
            let role:String=r.get(1)?;
            let parent:Option<i64>=r.get(2)?;
            let status:Option<String>=r.get(3)?;
            let id:Option<String>=r.get(4)?;
            let step:Option<String>=r.get(5)?;
            let artifact = r.get::<_, Option<String>>(6)?.and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
            Ok((session,json!({"role":role,"parent":parent,"task":status.map(|s|json!({"status":s,"id":id,"step":step,"artifact":artifact}))})))
        }).map_err(err)?;
        rows.collect::<Result<BTreeMap<_,_>,_>>().map_err(err)
    })?;
    for owner in owners {
        let sessions = agent_session::plugin_agent_session_list(store, &owner, json!({}))?;
        for s in sessions["sessions"].as_array().into_iter().flatten() {
            let Some(link) = links.get(s["id"].as_str().unwrap_or("")) else {
                continue;
            };
            let mut row = s.clone();
            row["owner"] = json!(owner);
            row["latest"] = link["task"].clone();
            row["parent"] = link["parent"].clone();
            row["role"] = link["role"].clone();
            result.push(row)
        }
    }
    Ok(json!(result))
}
pub(crate) fn session(store: &AgentStore, p: Value) -> Result<Value, String> {
    let owner = text(&p, "owner")?;
    authorize(store, owner)?;
    let thread = text(&p, "sessionId")?;
    let mut result = agent_session::plugin_agent_session_get(store, owner, p.clone())?;
    let managed = store
        .state
        .lock()
        .map_err(err)?
        .sessions
        .iter()
        .find(|session| {
            session
                .worker_binding
                .as_ref()
                .is_some_and(|binding| binding.thread_id == thread)
        })
        .cloned();
    if let Some(session) = managed {
        result["harnessInteractions"] = json!(store.harnesses.interactions(session.id)?);
        result["session"]["updatedAt"] = json!(session.updated_at);
        result["session"]["running"] = json!(session.running_turn_id.is_some());
        if let Some(entries) = result["session"]["entries"].as_array_mut() {
            let answered = store.tasks.query(|db| {
                let mut query = db
                    .prepare(
                        "SELECT turn,id,question,answer FROM worker_questions
                     WHERE session=? AND answer IS NOT NULL ORDER BY rowid",
                    )
                    .map_err(err)?;
                let rows = query
                    .query_map([session.id as i64], |row| {
                        Ok((
                            row.get::<_, i64>(0)? as u64,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                        ))
                    })
                    .map_err(err)?;
                let mut answered = BTreeMap::<u64, Vec<_>>::new();
                for row in rows {
                    let (turn, id, question, answer) = row.map_err(err)?;
                    answered
                        .entry(turn)
                        .or_default()
                        .push((id, question, answer));
                }
                Ok(answered)
            })?;
            for turn in &session.turns {
                let status = match turn.status {
                    crate::agent::TurnStatus::Queued | crate::agent::TurnStatus::Running => {
                        "running"
                    }
                    crate::agent::TurnStatus::WaitingAsyncTool => "waiting",
                    crate::agent::TurnStatus::Completed => "completed",
                    crate::agent::TurnStatus::Failed => "failed",
                };
                entries.push(json!({"id":format!("managed-{}-user",turn.id), "role":"user","content":turn.prompt,"createdAt":session.updated_at,"run":null}));
                if let Some(answers) = answered.get(&turn.id) {
                    for (id, question, answer) in answers {
                        entries.extend([
                            json!({"id":id, "role":"assistant", "content":question, "createdAt":session.updated_at, "run":null}),
                            json!({"id":format!("{id}-answer"), "role":"user", "content":answer, "createdAt":session.updated_at, "run":null}),
                        ]);
                    }
                }
                entries.push(json!({"id":format!("managed-{}-assistant",turn.id), "role":"assistant",
                        "content":if status == "running" { &turn.partial_response } else { &turn.response },
                        "createdAt":session.updated_at,"run":{"status":status,"eventViews":turn.event_views,
                            "toolCalls":[],"pendingMessage":turn.pending_async_tool.as_ref().map(|pending| &pending.pending_message),
                            "error":(status == "failed").then_some(&turn.response)}}));
            }
        }
        result["capabilities"] =
            crate::capabilities::runs(store, json!({"sessionId":session.id}))?["runs"].clone();
    }
    result["runs"] = json!(runs(store, None, Some(thread))?);
    if let Some((_, source)) = view_thread_context(store, thread, owner)? {
        result["sourceSessionId"] = json!(source);
    }
    Ok(result)
}

fn find_workers(store: &AgentStore, parent: u64, input: &Value) -> Result<Value, String> {
    if let Some(session) = optional_text(input, "sessionId") {
        let owner = text(input, "owner")?;
        if runs(store, Some(parent), Some(session))?
            .iter()
            .all(|run| run["owner"] != owner)
        {
            return Err("Unrelated worker session.".into());
        }
        let record =
            agent_session::plugin_agent_session_get(store, owner, json!({"sessionId":session}))?;
        let agents: Vec<_> = record["session"]["agentTools"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|a| json!({"id":a["id"],"name":a["name"],"description":a["description"]}))
            .collect();
        return Ok(json!({"sessionId":session,"agents":agents}));
    }

    let query = optional_text(input, "query")
        .unwrap_or_default()
        .to_lowercase();
    let object_query = optional_text(input, "objectQuery")
        .unwrap_or_default()
        .to_lowercase();
    let selected_owner = optional_text(input, "owner");
    let mut items = catalog(store)?;
    items.retain(|owner, roles| {
        if selected_owner.is_some_and(|selected| selected != owner) {
            return false;
        }
        roles.retain_mut(|role| {
            let searchable =
                format!("{owner} {} {} {}", role.id, role.name, role.description).to_lowercase();
            if !query
                .split_whitespace()
                .all(|word| searchable.contains(word))
            {
                return false;
            }
            role.targets.retain(|object| {
                object.title.to_lowercase().contains(&object_query)
                    || object.id.to_lowercase().contains(&object_query)
            });
            role.targets.truncate(20);
            object_query.is_empty() || !role.targets.is_empty()
        });
        !roles.is_empty()
    });
    Ok(json!(items))
}

pub(crate) fn tool_definitions() -> Vec<(&'static str, &'static str, Value)> {
    let string = || json!({"type":"string"});
    [
        ("find_workers","Find available workers by capability or plugin. Use objectQuery for legacy workers with named targets.",json!({"query":string(),"objectQuery":string(),"owner":string(),"sessionId":string()}),vec![]),
        ("invoke_worker","Start a background worker. Use exact owner and role IDs returned by find_workers. Include the exact object reference when provided.",json!({"owner":string(),"role":string(),"scope":string(),"object":{"type":"object","properties":{"pluginId":string(),"kind":string(),"id":string()},"required":["pluginId","kind","id"]},"message":string()}),vec!["owner","role","message"]),
        ("list_worker_runs","Inspect the workers delegated by this conversation",json!({}),vec![]),
        ("send_worker_message","Continue an existing delegated conversation",json!({"owner":string(),"sessionId":string(),"delegateId":string(),"message":string()}),vec!["owner","sessionId","message"]),
        ("cancel_worker","Cancel a worker task linked to this conversation.",json!({"taskId":string()}),vec!["taskId"]),
    ].into_iter().map(|(id, description, properties, required)| {
        (id, description, json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}))
    }).collect()
}

pub(crate) fn call_tool(
    app: &RuntimeContext,
    parent: u64,
    turn_id: u64,
    id: &str,
    input: Value,
) -> Result<Value, String> {
    let store = &app.store;
    if matches!(
        id,
        "invoke_worker" | "send_worker_message" | "cancel_worker"
    ) {
        let receipt = store
            .state
            .lock()
            .map_err(err)?
            .session(parent)
            .and_then(|session| session.turns.iter().find(|turn| turn.id == turn_id))
            .and_then(|turn| turn.worker_event)
            .is_some_and(|event| event > 0);
        if receipt {
            return Err("A Worker receipt does not authorize new work.".into());
        }
    }
    match id {
        "find_workers" => find_workers(store, parent, &input),
        "list_worker_runs" => Ok(json!(runs(store, Some(parent), None)?)),
        "cancel_worker" => {
            let task = text(&input, "taskId")?;
            let linked: bool = store.tasks.query(|db| {
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM worker_messages WHERE task=? AND parent=?)",
                    params![task, parent as i64],
                    |row| row.get(0),
                )
                .map_err(err)
            })?;
            if !linked {
                return Err("Worker task is unavailable to this conversation.".into());
            }
            workspace_task(app, json!({"taskId":task,"action":"cancel"}))
        }
        "invoke_worker" | "send_worker_message" => {
            use std::hash::{Hash, Hasher};
            let mut request = input;
            let mut hash = std::hash::DefaultHasher::new();
            (id, request.to_string()).hash(&mut hash);
            let key = format!("router-{parent}-{turn_id}-{}", hash.finish());
            let object = request
                .as_object_mut()
                .ok_or("Worker request must be an object.")?;
            object.insert("requestKey".into(), json!(key));
            object.insert("originTurn".into(), json!(turn_id));
            if id == "invoke_worker"
                && object
                    .get("role")
                    .is_some_and(|role| role == PLUGIN_AGENT_ROLE)
            {
                object.insert("fresh".into(), json!(true));
            }
            send(store, Some(parent), request)
        }
        _ => Err("Unknown Worker tool.".into()),
    }
}

pub(crate) fn tools(app: &RuntimeContext, parent: u64, turn_id: u64) -> Vec<AgentTool> {
    tool_definitions()
        .into_iter()
        .map(|(id, description, schema)| {
            let app = app.clone();
            AgentTool::blocking(id, id, description, schema, move |call, _| {
                let result = call_tool(&app, parent, turn_id, id, call.input)?;
                Ok(AgentToolExecution::Completed(AgentToolResult::new(
                    result.to_string(),
                )))
            })
        })
        .collect()
}
pub(crate) fn start_dispatcher(app: &RuntimeContext) {
    let Ok(mut slot) = app.store.worker_dispatcher.lock() else {
        return;
    };
    if slot.is_some() {
        return;
    }
    let weak = std::sync::Arc::downgrade(&app.store);
    let emit = app.emit_event.clone();
    *slot = Some(tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(600)).await;
            let Some(store) = weak.upgrade() else { break };
            let ctx = RuntimeContext::new(store.clone(), emit.clone());
            if let Err(error) = resume_workers(&store) {
                eprintln!("Worker continuation: {error}");
            }
            if let Err(error) = deliver_answers(&ctx) {
                eprintln!("Worker answers: {error}");
            }
            if let Ok(claim) = store
                .tasks
                .rpc(CUSTOM, "tasks.claim", json!({"kinds":[AGENT_KIND]}))
            {
                if !claim.is_null() {
                    tokio::spawn(managed_worker(ctx.clone(), claim));
                }
            }
            if let Ok(claim) = store
                .tasks
                .rpc(CUSTOM, "tasks.claim", json!({"kinds":[KIND]}))
            {
                if !claim.is_null() {
                    tokio::spawn(configured_worker(ctx.clone(), claim));
                }
            }
            if let Err(e) = deliver(&ctx) {
                eprintln!("Worker delivery: {e}");
            }
            if let Err(error) = crate::capabilities::deliver(&ctx) {
                eprintln!("Plugin tool delivery: {error}");
            }
        }
    }));
}

fn worker_session_id(app: &RuntimeContext, claim: &Value) -> Result<(u64, i64), String> {
    let store = &app.store;
    let input = &claim["input"];
    let thread = text(input, "sessionId")?;
    let owner = text(input, "owner")?;
    let task_id = text(&claim["task"], "id")?;
    let cursor = store.tasks.query(|db| {
        db.query_row(
            "SELECT m.rowid FROM worker_messages m JOIN worker_threads w ON w.session=m.session
         WHERE m.task=? AND w.session=? AND w.owner=?",
            params![task_id, thread, owner],
            |row| row.get::<_, i64>(0),
        )
        .map_err(err)
    })?;
    let mut state = store.state.lock().map_err(err)?;
    if owner != CUSTOM {
        let plugin = state.plugins.manifest_for(owner)?;
        if !plugin.enabled {
            return Err("The Worker plugin is disabled.".into());
        }
        if input["pluginVersion"]
            .as_str()
            .is_some_and(|version| version != plugin.version)
        {
            return Err("The Worker plugin version changed. Start a new task.".into());
        }
    }
    if let Some(session) = state.sessions.iter().find(|session| {
        session
            .worker_binding
            .as_ref()
            .is_some_and(|binding| binding.thread_id == thread)
    }) {
        return Ok((session.id, cursor));
    }
    if state
        .sessions
        .iter()
        .filter(|session| session.worker_binding.is_some())
        .count()
        >= crate::state::MAX_WORKSPACE_NODES
    {
        return Err("The workspace Worker session limit has been reached.".into());
    }
    let profile = serde_json::from_value::<crate::agent::AgentAppConfig>(input["profile"].clone())
        .map_err(err)?;
    let session_id = state.next_session_id;
    let mut session = crate::state::persistence::seeded_session(
        session_id,
        profile.name.clone(),
        Some(profile.id),
    );
    session.messages.clear();
    session.memory.clear();
    session.worker_binding = Some(crate::agent::composition::WorkerSessionBinding {
        thread_id: thread.into(),
        profile,
    });
    let previous = state.clone();
    state.next_session_id += 1;
    state.sessions.push(std::sync::Arc::new(session));
    if let Err(error) = state.persist(&store.project_root) {
        *state = previous;
        return Err(error);
    }
    Ok((session_id, cursor))
}

async fn managed_worker(app: RuntimeContext, claim: Value) {
    use crate::agent::turn::start::{continue_turn, start_router_turn, stop_session_turn};
    use crate::agent::TurnStatus;
    let store = &app.store;
    let auth = json!({"taskId":claim["task"]["id"],"leaseToken":claim["leaseToken"]});
    let run = async {
        let owner = text(&claim["input"], "owner")?;
        if owner != CUSTOM {
            let needs_tools = !store.state.lock().map_err(err)?.plugins.manifest_for(owner)?
                .contributes.tools().is_empty();
            if needs_tools {
                let ready = || store.capability_handlers.lock().map_err(err)
                    .map(|handlers| handlers.get(owner).is_some_and(|(_, ids)| !ids.is_empty()));
                if !ready()? {
                    let _ = app.emit("worker://activate", json!({"pluginId":owner}));
                    tokio::time::timeout(Duration::from_secs(12), async {
                        while !ready()? {
                            tokio::time::sleep(Duration::from_millis(150)).await;
                        }
                        Ok::<_, String>(())
                    }).await.map_err(|_| "The Worker plugin tools did not start. Reload the plugin and continue the task.")??;
                }
            }
        }
        let (session_id, cursor) = worker_session_id(&app, &claim)?;
        let get_turn = || store.state.lock().map_err(err).map(|state| state.session(session_id)
            .and_then(|session| session.turns.iter().find(|turn| turn.worker_event == Some(cursor)).cloned()));
        match get_turn()? {
            None => {
                let input = &claim["input"];
                start_router_turn(&app, store, RunSessionTurnInput {
                    session_id,
                    request_id: None,
                    text: text(input, "message")?.into(),
                    images: Vec::new(),
                    object: serde_json::from_value(input["object"].clone()).map_err(err)?,
                    prompt_id: None,
                }, Some(cursor))?;
            }
            Some(turn) if matches!(turn.status, TurnStatus::Failed) => {
                let outcome = claim["resume"]["toolResult"].as_object().map(|value| json!(value));
                if outcome.is_none() && claim["checkpoint"]["capabilityCall"].is_string() {
                    return Err("The interrupted tool outcome must be resolved before continuing.".into());
                }
                continue_turn(&app, store, session_id, turn.id, outcome)?;
            }
            Some(_) => {}
        }
        if let Some(turn) = get_turn()? {
            store.tasks.transaction(|db| db.execute(
                "INSERT OR IGNORE INTO worker_agent_turns (session,turn,message) VALUES(?,?,?)",
                params![session_id as i64, turn.id as i64, cursor],
            ).map(|_| ()).map_err(err))?;
            let _ = app.emit("capabilities://changed", json!({}));
        }
        let mut heartbeat = tokio::time::interval(Duration::from_secs(3));
        loop {
            if let Some(turn) = get_turn()? {
                match turn.status {
                    TurnStatus::Completed => {
                        let cards = crate::capabilities::runs(store, json!({"sessionId":session_id}))?;
                        let artifact = cards["runs"].as_array().into_iter().flatten()
                            .find(|run| run["turnId"] == turn.id && !run["artifact"].is_null())
                            .map(|run| run["artifact"].clone());
                        return Ok(("completed",json!({"text":turn.response,"artifact":artifact}),Value::Null));
                    }
                    TurnStatus::Failed => return Err(turn.response),
                    _ => {}
                }
                if let Some(call) = waiting_call(store, session_id, turn.id)? {
                    return Ok(("waiting_input",
                        json!({"reason":"capability","pendingMessage":"Waiting for a plugin tool decision."}),
                        json!({"capabilityCall":call}),
                    ));
                }
                if let Some((id, question)) = pending_question(store, session_id, turn.id)? {
                    return Ok(("waiting_input",
                        json!({"reason":"clarification","pendingMessage":question}),
                        json!({"questionId":id}),
                    ));
                }
            }
            tokio::select! {
                _ = heartbeat.tick() => {
                    match store.tasks.rpc(CUSTOM, "tasks.heartbeat", auth.clone()) {
                        Ok(task) if task["status"] == "running" => {}
                        Ok(task) if task["status"] == "cancelling" => {
                            let _ = stop_session_turn(&app, store, session_id);
                            crate::capabilities::cancel_worker_calls(store, session_id)?;
                            return Err("Worker stopped.".into());
                        }
                        _ => {
                            let _ = stop_session_turn(&app, store, session_id);
                            return Err("Worker lease was lost.".into());
                        }
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(150)) => {}
            }
        }
    }.await;
    let mut finish = auth;
    match run {
        Ok((status, value, checkpoint)) => {
            finish["status"] = json!(status);
            finish["result"] = value;
            finish["checkpoint"] = checkpoint;
        }
        Err(error) => {
            finish["status"] = json!("failed");
            finish["error"] = json!(error);
        }
    }
    let _ = store.tasks.rpc(CUSTOM, "tasks.finish", finish);
}

fn waiting_call(store: &AgentStore, session: u64, turn: u64) -> Result<Option<String>, String> {
    store.tasks.query(|db| {
        db.query_row(
            "SELECT c.id FROM capability_calls c LEFT JOIN tasks t ON t.id=c.task
         WHERE c.session=? AND c.turn=? AND c.delivered=0
         AND (c.status='approval' OR json_extract(t.summary,'$.status')='waiting_input')
         ORDER BY c.rowid LIMIT 1",
            params![session as i64, turn as i64],
            |row| row.get(0),
        )
        .optional()
        .map_err(err)
    })
}

pub(crate) fn question_schema() -> Value {
    json!({"type":"object","properties":{"question":{"type":"string"}},"required":["question"],"additionalProperties":false})
}

pub(crate) fn ask_user(
    store: &AgentStore,
    session: u64,
    turn: u64,
    input: &Value,
    provider_call: Option<&str>,
) -> Result<(String, String), String> {
    let question = text(input, "question")?;
    if question.len() > 4096 {
        return Err("The Worker question is too long.".into());
    }
    let id = format!(
        "worker-question-{session}-{turn}-{}",
        crate::util::unique_stamp()
    );
    store.tasks.transaction(|db| {
        let awaiting: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM worker_questions WHERE session=? AND turn=? AND delivered=0)",
            params![session as i64, turn as i64], |row| row.get(0),
        ).map_err(err)?;
        if awaiting {
            return Err("This Worker already has a pending question.".into());
        }
        db.execute("INSERT INTO worker_questions(id,session,turn,question,provider_call) VALUES(?,?,?,?,?)",
            params![id,session as i64,turn as i64,question,provider_call.unwrap_or(&id)]).map_err(err)?;
        Ok((id, question.into()))
    })
}

fn pending_question(
    store: &AgentStore,
    session: u64,
    turn: u64,
) -> Result<Option<(String, String)>, String> {
    store.tasks.query(|db| db.query_row(
        "SELECT id,question FROM worker_questions WHERE session=? AND turn=? AND delivered=0 AND answer IS NULL",
        params![session as i64, turn as i64], |row| Ok((row.get(0)?,row.get(1)?)),
    ).optional().map_err(err))
}

fn deliver_answers(app: &RuntimeContext) -> Result<(), String> {
    let store = &app.store;
    let answers = store.tasks.query(|db| {
        let mut query = db.prepare(
            "SELECT q.id,q.session,q.turn,q.provider_call,q.answer,w.id,json_extract(w.summary,'$.status')
             FROM worker_questions q JOIN worker_agent_turns a ON a.session=q.session AND a.turn=q.turn
             JOIN worker_messages m ON m.rowid=a.message JOIN tasks w ON w.id=m.task
             WHERE q.answer IS NOT NULL AND q.delivered=0 AND json_extract(w.summary,'$.status') IN ('waiting_input','running','interrupted') LIMIT 100"
        ).map_err(err)?;
        let rows = query.query_map([], |row| Ok((
            row.get::<_,String>(0)?,row.get::<_,i64>(1)? as u64,row.get::<_,i64>(2)? as u64,
            row.get::<_,String>(3)?,row.get::<_,String>(4)?,row.get::<_,String>(5)?,row.get::<_,String>(6)?,
        ))).map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    })?;
    for (id, session, turn, provider_call, answer, task, task_status) in answers {
        if store.turn_tasks.lock().map_err(err)?.contains_key(&session) {
            continue;
        }
        let status = store
            .state
            .lock()
            .map_err(err)?
            .session(session)
            .and_then(|state| {
                state
                    .turns
                    .iter()
                    .find(|entry| entry.id == turn)
                    .map(|entry| entry.status)
            });
        if matches!(status, Some(crate::agent::TurnStatus::WaitingAsyncTool)) {
            let resumed = crate::agent::turn::start::start_capability_resume(
                app,
                store,
                crate::agent::ResumeRunInput {
                    session_id: session,
                    turn_id: turn,
                    result: answer.clone(),
                    ok: true,
                    metadata: Some(json!({"capabilityCall":id,"callId":provider_call})),
                },
            );
            if resumed.is_err() {
                continue;
            }
        } else if !matches!(
            status,
            Some(crate::agent::TurnStatus::Failed | crate::agent::TurnStatus::Completed)
        ) {
            continue;
        }
        store.tasks.transaction(|db| {
            if matches!(task_status.as_str(), "waiting_input" | "interrupted") {
                handle_rpc(
                    db,
                    CUSTOM,
                    "tasks.resume_worker",
                    json!({
                        "taskId":task,"input":{"toolResult":{"questionId":id,"answer":answer}},
                    }),
                )?;
            }
            db.execute("UPDATE worker_questions SET delivered=1 WHERE id=?", [&id])
                .map_err(err)?;
            Ok(())
        })?;
    }
    Ok(())
}

fn resume_workers(store: &AgentStore) -> Result<(), String> {
    store.tasks.transaction(|db| {
        let mut query = db.prepare(
            "SELECT w.id,c.id,c.status,c.owner,c.task,json_extract(t.summary,'$.status')
             FROM tasks w JOIN worker_messages m ON m.task=w.id
             JOIN worker_agent_turns a ON a.message=m.rowid
             JOIN capability_calls c ON c.session=a.session AND c.turn=a.turn
             LEFT JOIN tasks t ON t.id=c.task
             WHERE w.plugin_id=? AND json_extract(w.summary,'$.kind')=?
               AND json_extract(w.summary,'$.status') IN ('waiting_input','interrupted')
               AND (c.status='denied' OR json_extract(t.summary,'$.status') IN ('completed','failed','cancelled'))
               AND (c.id=json_extract(w.data,'$.checkpoint.capabilityCall') OR
                   (json_extract(w.summary,'$.status')='interrupted' AND c.delivered=0))
             ORDER BY c.rowid DESC LIMIT 100"
        ).map_err(err)?;
        let rows = query.query_map(params![CUSTOM, AGENT_KIND], |row| Ok((
            row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,
            row.get::<_,String>(3)?,row.get::<_,Option<String>>(4)?,row.get::<_,Option<String>>(5)?,
        ))).map_err(err)?;
        let mut seen = std::collections::BTreeSet::new();
        for row in rows {
            let (worker, call, decision, owner, task, status) = row.map_err(err)?;
            if !seen.insert(worker.clone()) { continue; }
            let outcome = if let Some(task) = task {
                let detail = handle_rpc(db, &owner, "tasks.get", json!({"taskId":task}))?;
                json!({"callId":call,"taskId":task,"status":status,"result":detail["result"],"error":detail["error"]})
            } else {
                json!({"callId":call,"status":decision})
            };
            handle_rpc(db, CUSTOM, "tasks.resume_worker", json!({
                "taskId":worker,"input":{"toolResult":outcome}
            }))?;
        }
        Ok(())
    })
}
async fn configured_worker(app: RuntimeContext, claim: Value) {
    let store = &app.store;
    let input = &claim["input"];
    let task_id = claim["task"]["id"].as_str().unwrap_or_default();
    let auth = json!({"taskId":task_id,"leaseToken":claim["leaseToken"]});
    let run = async {
        let worker = input["role"].as_str().and_then(|id| id.parse::<u64>().ok());
        let profile = store
            .state
            .lock()
            .map_err(err)?
            .agent_apps
            .iter()
            .find(|agent| Some(agent.id) == worker)
            .cloned()
            .ok_or("Worker no longer exists.")?;
        let session_id = text(input, "sessionId")?;
        let prior = agent::with_sessions(store, CUSTOM, |sessions, _| {
            let session = sessions.load(session_id)?;
            let entry = session
                .entries
                .windows(2)
                .find(|pair| pair[0].meta["taskId"] == task_id);
            Ok(entry.and_then(|pair| {
                pair[1]
                    .run
                    .as_ref()
                    .map(|run| (run.status, run.run_id.clone(), pair[1].content.clone()))
            }))
        })?;
        let progress = || {
            Some(agent::PluginProgressSink::new(
                app.emit_event.clone(),
                CUSTOM,
                task_id,
            ))
        };
        if let Some((status, run_id, reply)) = prior {
            use crate::plugins::agent_sessions::SessionRunStatus;
            if status == SessionRunStatus::Completed {
                return Ok(json!({"text":reply}));
            }
            if let Some(run_id) = run_id {
                return agent::plugin_agent_task_retry(
                    store,
                    CUSTOM,
                    json!({"runId":run_id}),
                    progress(),
                )
                .await;
            }
            return Err("This operation was interrupted before its result was recorded.".into());
        }
        agent::plugin_agent_task_start(store,CUSTOM,json!({
            "agentAppId":profile.id,"systemPrompt":profile.system_prompt,"userPrompt":input["message"],
            "sessionId":session_id,"temperature":profile.temperature,"messageMeta":{"taskId":task_id},
        }),progress()).await
    };
    tokio::pin!(run);
    let result = loop {
        tokio::select! {
            result=&mut run=>break result,
            _=tokio::time::sleep(Duration::from_secs(4))=>match store.tasks.rpc(CUSTOM,"tasks.heartbeat",auth.clone()){
                Ok(task) if task["status"]=="running"=>(),
                Ok(task) if task["status"]=="cancelling"=>{
                    let _ = agent_session::plugin_agent_session_stop(store,CUSTOM,json!({"sessionId":input["sessionId"]}));
                }
                _=>break Err("Worker stopped.".into())
            }
        }
    };
    let mut finish = auth;
    match result {
        Ok(v) => {
            finish["status"] = json!("completed");
            finish["result"] = v["text"].clone();
        }
        Err(e) => {
            finish["status"] = json!("failed");
            finish["error"] = json!(e);
        }
    }
    let _ = store.tasks.rpc(CUSTOM, "tasks.finish", finish);
}
pub(crate) fn enqueue_message(
    app: &RuntimeContext,
    store: &AgentStore,
    input: RunSessionTurnInput,
) -> Result<crate::agent::AppSnapshot, String> {
    crate::agent::turn::start::prepare_turn_request(input.text.clone(), input.images.clone())?;
    if let Some(id) = &input.prompt_id {
        crate::prompts::get(store, json!({"id":id}))?;
    }
    {
        let state = store.state.lock().map_err(err)?;
        if state
            .session(input.session_id)
            .is_none_or(|session| session.worker_binding.is_some())
        {
            return Err("Session was not found.".into());
        }
        state.session_execution_root(input.session_id)?;
    }
    let id = input
        .request_id
        .clone()
        .unwrap_or_else(|| crate::util::unique_stamp().to_string());
    if id.is_empty() || id.len() > 128 {
        return Err("Invalid conversation request ID.".into());
    }
    let source = format!("message:{id}");
    let payload = serde_json::to_string(&input).map_err(err)?;
    store.tasks.transaction(|db| {
        db.execute(
            "INSERT OR IGNORE INTO router_inbox(session,source,payload) VALUES(?,?,?)",
            params![input.session_id as i64, source, payload],
        )
        .map_err(err)?;
        let matches = db
            .query_row(
                "SELECT payload=?3 FROM router_inbox WHERE session=?1 AND source=?2",
                params![input.session_id as i64, source, payload],
                |row| row.get::<_, bool>(0),
            )
            .map_err(err)?;
        if !matches {
            return Err("This conversation request ID was already used.".into());
        }
        Ok(())
    })?;
    drain_inbox(app, Some(input.session_id))?;
    Ok(store
        .state
        .lock()
        .map_err(err)?
        .snapshot_for(!crate::runtime::events::scoped(app)))
}

fn drain_inbox(app: &RuntimeContext, only_session: Option<u64>) -> Result<(), String> {
    let pending = app.store.tasks.query(|db| {
        let mut query = db.prepare(
            "SELECT cursor,session,payload,receipt FROM router_inbox r WHERE consumed=0
             AND (?1 IS NULL OR session=?1)
             AND cursor=(SELECT MIN(cursor) FROM router_inbox WHERE consumed=0 AND session=r.session)
             ORDER BY cursor LIMIT 128"
        ).map_err(err)?;
        let rows = query.query_map([only_session.map(|id| id as i64)], |row| Ok((
            row.get::<_,i64>(0)?, row.get::<_,i64>(1)? as u64, row.get::<_,String>(2)?, row.get::<_,Option<i64>>(3)?,
        ))).map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    })?;
    for (cursor, session, payload, receipt) in pending {
        let exists = {
            let state = app.store.state.lock().map_err(err)?;
            if state.session(session).is_some() && state.ensure_can_start_turn(session).is_err() {
                continue;
            }
            state.session(session).is_some()
        };
        if exists {
            let request = serde_json::from_str::<RunSessionTurnInput>(&payload).map_err(err)?;
            if crate::agent::turn::start::start_router_turn(
                app,
                &app.store,
                request,
                Some(receipt.unwrap_or(-cursor)),
            )
            .is_err()
            {
                continue;
            }
        }
        app.store.tasks.transaction(|db| {
            db.execute("UPDATE router_inbox SET consumed=1 WHERE cursor=?", [cursor]).map_err(err)?;
            // Keep a bounded deduplication history for completed ingress. Pending events remain durable.
            db.execute("DELETE FROM router_inbox WHERE consumed=1 AND session=?1 AND cursor < COALESCE((SELECT cursor FROM router_inbox WHERE consumed=1 AND session=?1 ORDER BY cursor DESC LIMIT 1 OFFSET 511),0)", [session as i64]).map_err(err)?;
            Ok(())
        })?;
    }
    Ok(())
}

fn deliver(app: &RuntimeContext) -> Result<(), String> {
    app.store.tasks.transaction(|db| {
        let mut q = db.prepare("SELECT o.cursor,COALESCE(json_extract(t.summary,'$.title'),o.task),o.parent,o.status,o.body,o.task
             FROM worker_outbox o LEFT JOIN tasks t ON t.id=o.task ORDER BY o.cursor LIMIT 128").map_err(err)?;
        let rows = q.query_map([], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?,
            r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,String>(5)?))).map_err(err)?;
        for row in rows {
            let (cursor, title, parent, status, body, task_id) = row.map_err(err)?;
            let text = format!("[Daily Worker receipt]\nTask {task_id} ({title})\nStatus: {status}\nResult: {body}");
            let payload = json!({"sessionId":parent,"text":text}).to_string();
            db.execute("INSERT OR IGNORE INTO router_inbox(session,source,payload,receipt) VALUES(?,?,?,?)",
                params![parent, format!("worker:{cursor}"), payload, cursor]).map_err(err)?;
            db.execute("DELETE FROM worker_outbox WHERE cursor=?", [cursor]).map_err(err)?;
        }
        Ok(())
    })?;
    drain_inbox(app, None)
}

pub(crate) fn workspace_task(app: &RuntimeContext, input: Value) -> Result<Value, String> {
    let status = app.store.tasks.workspace_task(input.clone())?;
    if input["action"] != "cancel"
        || status["status"] != "cancelled"
        || status["kind"] != AGENT_KIND
    {
        return Ok(status);
    }
    let task = text(&input, "taskId")?;
    let registered = app.store.tasks.query(|db| db.query_row(
        "SELECT a.session,a.turn FROM worker_agent_turns a JOIN worker_messages m ON m.rowid=a.message WHERE m.task=?",
        [task], |row| Ok((row.get::<_,i64>(0)? as u64, row.get::<_,i64>(1)? as u64)),
    ).optional().map_err(err))?;
    if let Some((session_id, turn_id)) = registered {
        let _ = crate::agent::turn::start::stop_session_turn(app, &app.store, session_id);
        crate::capabilities::cancel_worker_calls(&app.store, session_id)?;
        let waiting = app
            .store
            .state
            .lock()
            .map_err(err)?
            .session(session_id)
            .and_then(|session| session.turns.iter().find(|turn| turn.id == turn_id))
            .is_some_and(|turn| matches!(turn.status, crate::agent::TurnStatus::WaitingAsyncTool));
        if waiting {
            crate::agent::turn::hooks::fail_turn_with_message(
                app,
                &app.store,
                session_id,
                turn_id,
                "Worker stopped.".into(),
            )?;
        }
    }
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::DailyRuntime;
    const OWNER: &str = "builtin.chart";

    fn setup() -> DailyRuntime {
        let rt = DailyRuntime::test_runtime();
        register(rt.store(),OWNER,json!([{"id":"edit","name":"Edit","description":"Edit a project","targets":[{"id":"a","title":"One"},{"id":"b","title":"Two"}]}])).unwrap();
        rt
    }
    fn submit(store: &AgentStore, parent: Option<u64>, scope: &str, message: &str) -> Value {
        send(
            store,
            parent,
            json!({"owner":OWNER,"role":"edit","scope":scope,"message":message}),
        )
        .unwrap()
    }
    #[test]
    fn directory_search_accepts_blank_optional_fields_and_multiple_keywords() {
        let rt = setup();
        let input = json!({"query":"project EDIT","objectQuery":"one","owner":"","sessionId":" "});
        let result = find_workers(rt.store(), 1, &input).unwrap();
        assert_eq!(result[OWNER][0]["id"], "edit");
        assert_eq!(
            result[OWNER][0]["targets"],
            json!([{"id":"a","title":"One"}])
        );

        let input = json!({"owner":OWNER,"sessionId":"unrelated"});
        assert_eq!(
            find_workers(rt.store(), 1, &input).unwrap_err(),
            "Unrelated worker session."
        );
    }
    #[test]
    fn scoped_messages_queue_and_wake_only_their_parent() {
        let rt = setup();
        let store = rt.store();
        assert!(send(
            store,
            Some(1),
            json!({"owner":OWNER,"role":"edit","message":"work"})
        )
        .is_err());
        let first = submit(store, Some(1), "a", "one");
        let second = submit(store, Some(1), "a", "two");
        assert_eq!(first["sessionId"], second["sessionId"]);
        assert!(send(
            store,
            Some(2),
            json!({"owner":OWNER,"sessionId":first["sessionId"],"message":"cross"})
        )
        .is_err());
        let claim = || {
            store
                .tasks
                .rpc(OWNER, "tasks.claim", json!({"kinds":[KIND]}))
                .unwrap()
        };
        let running = claim();
        assert_eq!(running["task"]["id"], first["task"]["id"]);
        assert!(claim().is_null());
        let independent = submit(store, None, "a", "timer");
        assert_ne!(independent["sessionId"], first["sessionId"]);
        assert_eq!(claim()["task"]["id"], independent["task"]["id"]);
        let finish = |task: &Value, status: &str| {
            store.tasks.rpc(OWNER,"tasks.finish",json!({"taskId":task["task"]["id"],"leaseToken":task["leaseToken"],"status":status,"result":"hello"})).unwrap()
        };
        finish(&running, "waiting_input");
        assert!(claim().is_null());
        let reply = send(
            store,
            None,
            json!({"owner":OWNER,"sessionId":first["sessionId"],"message":"yes","requestKey":"answer"}),
        )
        .unwrap();
        assert_eq!(reply["task"]["id"], first["task"]["id"]);
        let duplicate = send(store, None, json!({"owner":OWNER,"sessionId":first["sessionId"],"message":"yes","requestKey":"answer"})).unwrap();
        assert_eq!(duplicate["task"]["id"], first["task"]["id"]);
        let resumed = claim();
        assert_eq!(resumed["resume"]["result"], "yes");
        finish(&resumed, "completed");
        assert_eq!(claim()["task"]["id"], second["task"]["id"]);
        let count = store
            .tasks
            .transaction(|db| {
                db.query_row(
                    "SELECT count(*) FROM worker_outbox WHERE parent=1",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(err)
            })
            .unwrap();
        assert_eq!(count, 2);
    }
}
