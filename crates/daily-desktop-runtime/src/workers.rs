//! Workspace routing. A worker conversation owns its transcript; the task queue owns attempts.
use crate::agent::sdk::{AgentTool, AgentToolExecution, AgentToolResult};
use crate::agent::{AgentStore, RunSessionTurnInput};
use crate::plugins::rpc::{agent, agent_session};
use crate::runtime::context::RuntimeContext;
use crate::tasks::handle_rpc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::atomic::Ordering, time::Duration};

pub(crate) const CUSTOM: &str = "daily.configured";
const KIND: &str = "daily.worker.message";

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
    roles.retain(|owner, _| state.plugins.manifest_for(owner).is_ok_and(|p| p.enabled && p.contributes.tools().is_empty()));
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
fn target(role: &WorkerRole, scope: Option<&str>, owner: &str) -> Result<(String, String), String> {
    if owner == CUSTOM {
        return Ok((role.id.clone(), role.name.clone()));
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
        store.tasks.transaction(|db| {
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
            && store.state.lock().map_err(err)?.plugins.manifest_for(owner)
                .is_ok_and(|plugin| !plugin.contributes.tools().is_empty())
        {
            return Ok(WorkerRole { id: role_id.into(), name: role_id.into(), description: String::new(), targets: Vec::new() });
        }
        Err(error)
    })?;
    let (scope, title) = if let Some(id) = existing {
        let record =
            agent_session::plugin_agent_session_get(store, owner, json!({"sessionId":id}))?;
        if let Some(parent) = parent {
            let linked = store.tasks.transaction(|db| {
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
                let scopes = store.tasks.transaction(|db| {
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
        target(&role, scope.as_deref(), owner)?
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
    let request=json!({"parent":parent,"originTurn":p["originTurn"],"session":existing,"role":role.id,"scope":scope,"message":message,"delegate":delegate,"fresh":fresh}).to_string();
    store.tasks.transaction(|db|{
        let previous = db.query_row(
            "SELECT request,session,task FROM worker_requests WHERE owner=? AND key=?",
            params![owner,key],
            |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)),
        ).optional().map_err(err)?;
        if let Some((original, session, task))=previous {
            if original != request { return Err("Worker request key was already used.".into()); }
            let snapshot=handle_rpc(db,owner,"tasks.get",json!({"taskId":task}))?;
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
             WHERE m.session=? AND json_extract(t.summary,'$.status')='waiting_input' LIMIT 1",
            [&session],|r|r.get::<_,String>(0),
        ).optional().map_err(err)?;
        let task = if let Some(task)=waiting {
            {
                let detail = handle_rpc(db,owner,"tasks.get",json!({"taskId":task}))?;
                if matches!(detail["result"]["reason"].as_str(),Some("external"|"budget"|"configuration"|"project_changed")){
                    return Err("Open the plugin workbench to provide the required files or settings.".into());
                }
                handle_rpc(db,owner,"tasks.resume",json!({"taskId":task,"input":{"result":message}}))?
            }
        } else {
            let task=handle_rpc(db,owner,"tasks.submit",json!({
                "kind":KIND,"title":role.name,"scope":scope,"requestKey":key,
                "input":{"role":role.id,"delegateId":delegate,"message":message,"sessionId":session,"scope":scope},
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
    store.tasks.transaction(|db|{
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
    let links=store.tasks.transaction(|db|{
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
            let mut row = s.clone();
            row["owner"] = json!(owner);
            if let Some(run) = links.get(s["id"].as_str().unwrap_or("")) {
                row["latest"] = run["task"].clone();
                row["parent"] = run["parent"].clone();
                row["role"] = run["role"].clone()
            }
            result.push(row)
        }
    }
    Ok(json!(result))
}
pub(crate) fn session(store: &AgentStore, p: Value) -> Result<Value, String> {
    let owner = text(&p, "owner")?;
    authorize(store, owner)?;
    let mut result = agent_session::plugin_agent_session_get(store, owner, p.clone())?;
    result["runs"] = json!(runs(store, None, Some(text(&p, "sessionId")?))?);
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

pub(crate) fn tools(app: &RuntimeContext, parent: u64, turn_id: u64) -> Vec<AgentTool> {
    let string = || json!({"type":"string"});
    [
        ("find_workers","Find worker roles by keyword. Use objectQuery only for a named target. Set owner and sessionId only to discover agents inside an existing delegation, or use owner alone to filter by plugin.",json!({"query":string(),"objectQuery":string(),"owner":string(),"sessionId":string()}),vec![]),
        ("invoke_worker","Start a background worker. Use exact owner, role and target scope IDs returned by find_workers.",json!({"owner":string(),"role":string(),"scope":string(),"message":string()}),vec!["owner","role","message"]),
        ("list_worker_runs","Inspect the workers delegated by this conversation",json!({}),vec![]),
        ("send_worker_message","Continue an existing delegated conversation",json!({"owner":string(),"sessionId":string(),"delegateId":string(),"message":string()}),vec!["owner","sessionId","message"])
    ].into_iter().map(|(id,description,properties,required)|{
        let store=app.state();
        AgentTool::blocking(id,id,description,json!({"type":"object","properties":properties,"required":required}),move |call,_|{
            let result=match id{
                "find_workers"=>find_workers(&store,parent,&call.input)?,
                "list_worker_runs"=>json!(runs(&store,Some(parent),None)?),
                _=>{
                    use std::hash::{Hash, Hasher};
                    let mut request = call.input;
                    let mut hash = std::hash::DefaultHasher::new();
                    (id,request.to_string()).hash(&mut hash);
                    let key = format!("router-{parent}-{turn_id}-{}",hash.finish());
                    let object = request.as_object_mut().ok_or("Worker request must be an object.")?;
                    object.insert("requestKey".into(),json!(key));
                    object.insert("originTurn".into(),json!(turn_id));
                    send(&store,Some(parent),request)?
                }
            };
            Ok(AgentToolExecution::Completed(AgentToolResult::new(result.to_string())))
        })
    }).collect()
}
pub(crate) fn start_dispatcher(app: &RuntimeContext) {
    if app.store.router_started.swap(true, Ordering::AcqRel) {
        return;
    }
    let weak = std::sync::Arc::downgrade(&app.store);
    let emit = app.emit_event.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(600)).await;
            let Some(store) = weak.upgrade() else { break };
            let ctx = RuntimeContext::new(store.clone(), emit.clone());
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
    });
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
fn deliver(app: &RuntimeContext) -> Result<(), String> {
    let pending = app.store.tasks.transaction(|db| {
        let mut q = db
            .prepare("SELECT o.cursor,COALESCE(json_extract(t.summary,'$.title'),o.task),o.parent,o.status,o.body
             FROM worker_outbox o LEFT JOIN tasks t ON t.id=o.task ORDER BY o.cursor")
            .map_err(err)?;
        let rows = q
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)? as u64,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    })?;
    for (cursor, task, parent, status, body) in pending {
        let exists = {
            let state = app.store.state.lock().map_err(err)?;
            match state.session(parent) {
                Some(s) if s.running_turn_id.is_some() => continue,
                Some(_) => true,
                None => false,
            }
        };
        if exists {
            let prompt = format!("Worker {task} · {status}\n{body}");
            if crate::agent::turn::start::start_router_turn(
                app,
                &app.store,
                RunSessionTurnInput {
                    session_id: parent,
                    text: prompt,
                    images: vec![],
                    object: None,
                    prompt_id: None,
                },
                Some(cursor),
            )
            .is_err()
            {
                continue;
            }
        }
        app.store.tasks.transaction(|db| {
            db.execute("DELETE FROM worker_outbox WHERE cursor=?", [cursor])
                .map(|_| ())
                .map_err(err)
        })?;
    }
    Ok(())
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
