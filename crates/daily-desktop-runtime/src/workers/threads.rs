//! Worker thread lifecycle, view-scoped threads, message dispatch, and search.

use super::catalog::{authorize, catalog, has_managed_worker, role_for, worker_profile};
use super::*;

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

pub(super) fn runs(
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

pub(super) fn find_workers(
    store: &AgentStore,
    parent: u64,
    input: &Value,
) -> Result<Value, String> {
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
