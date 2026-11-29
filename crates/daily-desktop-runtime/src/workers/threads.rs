//! Worker thread lifecycle, view-scoped threads, message dispatch, and search.

use super::catalog::{authorize, catalog, role_for, worker_profile};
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

fn target(role: &WorkerRole, scope: Option<&str>, owner: &str) -> Result<(String, String), String> {
    if owner == CUSTOM {
        return Ok((role.id.clone(), role.name.clone()));
    }
    let scope = scope.unwrap_or("workspace");
    if scope.len() > 256 {
        return Err("Worker reference too long.".into());
    }
    Ok((scope.into(), role.name.clone()))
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
    let id = store.workers.transaction(|db| {
        let existing = db
            .query_row(
                "SELECT session FROM worker_view_threads WHERE owner=? AND object=? AND source=?",
                params![owner, object_json, source],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(err)?;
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
    store.workers.query(|db| {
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

pub(crate) fn send(store: &AgentStore, parent: Option<u64>, p: Value) -> Result<Value, String> {
    let owner = text(&p, "owner")?;
    authorize(store, owner)?;
    let message = text(&p, "message")?;
    if message.len() > 64 * 1024 {
        return Err("Worker message is too long.".into());
    }
    let existing = p["sessionId"].as_str();
    let saved_role = if let Some(id) = existing {
        store.workers.query(|db| {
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
    let role = role_for(store, owner, role_id)?;
    let view_context = existing
        .map(|id| view_thread_context(store, id, owner))
        .transpose()?
        .flatten();
    let (scope, title) = if let Some(id) = existing {
        let record =
            agent_session::plugin_agent_session_get(store, owner, json!({"sessionId":id}))?;
        if let Some(parent) = parent {
            let linked = store.workers.query(|db| {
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
        target(&role, optional_text(&p, "scope"), owner)?
    };
    let key = p["requestKey"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| crate::util::unique_stamp().to_string());
    if key.is_empty() || key.len() > 256 {
        return Err("Invalid worker request key.".into());
    }
    let fresh = p["fresh"].as_bool().unwrap_or(false);
    let previous = store
        .state
        .lock()
        .map_err(err)?
        .sessions
        .iter()
        .filter_map(|session| session.worker_binding.as_ref())
        .find(|binding| Some(binding.thread_id.as_str()) == existing)
        .map(|binding| binding.profile.clone());
    let profile = match previous {
        Some(profile) => profile,
        None => worker_profile(
            store,
            owner,
            &role,
            parent.or_else(|| view_context.as_ref().and_then(|(_, source)| *source)),
        )?,
    };
    let plugin_version = if owner != CUSTOM {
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
        if bound_object.as_ref().is_some_and(|bound| bound != object) {
            return Err("Worker object does not belong to the selected plugin.".into());
        }
    }
    let object = requested_object.or(bound_object);
    let mut request = json!({"parent":parent,"originTurn":p["originTurn"],"session":existing,"role":role.id,"scope":scope,"message":message,"fresh":fresh});
    if let Some(object) = &object {
        request["object"] = json!(object);
    }
    let request = request.to_string();

    enum SendPlan {
        Existing {
            session: String,
            task_id: String,
        },
        ReservedNew {
            session: String,
            task_id: String,
        },
        CheckQuestions {
            session: String,
            questions: Vec<(String, String)>,
        },
    }

    let origin_turn = parent.and(p["originTurn"].as_u64()).map(|id| id as i64);
    let candidate_task_id = crate::tasks::allocate_task_id();
    let plan = store.workers.transaction(|db| {
        if let Some((original, session, task_id)) = db
            .query_row(
                "SELECT request,session,task FROM worker_requests WHERE owner=? AND key=?",
                params![owner, key],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(err)?
        {
            if original != request {
                return Err("Worker request key was already used.".into());
            }
            return Ok(SendPlan::Existing { session, task_id });
        }

        let session = match existing {
            Some(id) => id.to_owned(),
            None if fresh => {
                let id = create_thread(db, store, owner, &role.id, &scope, &title)?;
                db.execute("INSERT INTO worker_manual_threads VALUES(?)", [&id])
                    .map_err(err)?;
                id
            }
            None => ensure_thread(db, store, owner, &role.id, &scope, &title, parent)?,
        };
        db.execute(
            "INSERT OR IGNORE INTO worker_threads VALUES(?,?,?,?)",
            params![session, owner, role.id, scope],
        )
        .map_err(err)?;
        let mut stmt = db
            .prepare(
                "SELECT q.id, m.task
                 FROM worker_questions q
                 JOIN worker_agent_turns a ON a.session=q.session AND a.turn=q.turn
                 JOIN worker_messages m ON m.rowid=a.message
                 WHERE m.session=? AND q.answer IS NULL AND q.delivered=0",
            )
            .map_err(err)?;
        let rows = stmt
            .query_map([&session], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(err)?;
        let questions = rows.collect::<Result<Vec<_>, _>>().map_err(err)?;
        if !questions.is_empty() {
            return Ok(SendPlan::CheckQuestions { session, questions });
        }

        let origin = parent.map(|n| n as i64).or(db
            .query_row(
                "SELECT parent FROM worker_messages WHERE session=? AND parent IS NOT NULL ORDER BY rowid DESC LIMIT 1",
                [&session],
                |r| r.get(0),
            )
            .optional()
            .map_err(err)?);
        db.execute(
            "INSERT INTO worker_messages(task,session,parent,origin_turn) VALUES(?,?,?,?)",
            params![candidate_task_id, session, origin, origin_turn],
        )
        .map_err(err)?;
        db.execute(
            "INSERT INTO worker_requests VALUES(?,?,?,?,?)",
            params![owner, key, request, session, candidate_task_id],
        )
        .map_err(err)?;
        Ok(SendPlan::ReservedNew {
            session,
            task_id: candidate_task_id.clone(),
        })
    })?;

    let submit_reserved = |session: &str, task_id: &str| -> Result<Value, String> {
        match store.tasks.submit_with_id(
            CUSTOM,
            task_id,
            json!({
                "kind": AGENT_KIND,
                "title": role.name,
                "scope": scope,
                "requestKey": format!("{owner}:{key}"),
                "input": {
                    "role": role.id,
                    "message": message,
                    "sessionId": session,
                    "scope": scope,
                    "owner": owner,
                    "profile": profile,
                    "object": object,
                    "pluginVersion": plugin_version,
                },
            }),
        ) {
            Ok(task) => Ok(task),
            Err(error) => {
                let _ = store.workers.transaction(|db| {
                    db.execute(
                        "DELETE FROM worker_requests WHERE owner=? AND key=? AND task=?",
                        params![owner, key, task_id],
                    )
                    .map_err(err)?;
                    db.execute("DELETE FROM worker_messages WHERE task=?", [task_id])
                        .map_err(err)?;
                    Ok(())
                });
                Err(error)
            }
        }
    };

    let (session, task) = match plan {
        SendPlan::Existing { session, task_id } => {
            let task_owner = store
                .tasks
                .get_owner(&task_id)?
                .ok_or_else(|| "Task storage: Query returned no rows".to_string())?;
            let snapshot = store
                .tasks
                .rpc(&task_owner, "tasks.get", json!({"taskId": task_id}))?;
            (session, snapshot)
        }
        SendPlan::ReservedNew { session, task_id } => {
            let task = submit_reserved(&session, &task_id)?;
            (session, task)
        }
        SendPlan::CheckQuestions { session, questions } => {
            let task_ids = questions
                .iter()
                .map(|(_, task)| task.clone())
                .collect::<Vec<_>>();
            let summaries = store.tasks.summaries_by_ids(&task_ids)?;
            let active_question = questions.into_iter().find(|(_, task)| {
                summaries.get(task).is_some_and(|meta| {
                    matches!(
                        meta.status.as_str(),
                        "running" | "waiting_input" | "interrupted"
                    )
                })
            });

            enum FollowUp {
                Existing { session: String, task_id: String },
                Answered { task_id: String },
                ReservedNew { task_id: String },
            }

            let follow_up = store.workers.transaction(|db| {
                if let Some((original, prev_session, task_id)) = db
                    .query_row(
                        "SELECT request,session,task FROM worker_requests WHERE owner=? AND key=?",
                        params![owner, key],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                            ))
                        },
                    )
                    .optional()
                    .map_err(err)?
                {
                    if original != request {
                        return Err("Worker request key was already used.".into());
                    }
                    return Ok(FollowUp::Existing {
                        session: prev_session,
                        task_id,
                    });
                }
                if let Some((question_id, task_id)) = active_question {
                    if db
                        .execute(
                            "UPDATE worker_questions SET answer=? WHERE id=? AND answer IS NULL",
                            params![message, question_id],
                        )
                        .map_err(err)?
                        == 1
                    {
                        db.execute(
                            "INSERT INTO worker_requests VALUES(?,?,?,?,?)",
                            params![owner, key, request, session, task_id],
                        )
                        .map_err(err)?;
                        return Ok(FollowUp::Answered { task_id });
                    }
                }
                let origin = parent.map(|n| n as i64).or(db
                    .query_row(
                        "SELECT parent FROM worker_messages WHERE session=? AND parent IS NOT NULL ORDER BY rowid DESC LIMIT 1",
                        [&session],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(err)?);
                db.execute(
                    "INSERT INTO worker_messages(task,session,parent,origin_turn) VALUES(?,?,?,?)",
                    params![candidate_task_id, session, origin, origin_turn],
                )
                .map_err(err)?;
                db.execute(
                    "INSERT INTO worker_requests VALUES(?,?,?,?,?)",
                    params![owner, key, request, session, candidate_task_id],
                )
                .map_err(err)?;
                Ok(FollowUp::ReservedNew {
                    task_id: candidate_task_id.clone(),
                })
            })?;

            match follow_up {
                FollowUp::Existing {
                    session: prev_session,
                    task_id,
                } => {
                    let task_owner = store
                        .tasks
                        .get_owner(&task_id)?
                        .ok_or_else(|| "Task storage: Query returned no rows".to_string())?;
                    let snapshot =
                        store
                            .tasks
                            .rpc(&task_owner, "tasks.get", json!({"taskId": task_id}))?;
                    (prev_session, snapshot)
                }
                FollowUp::Answered { task_id } => {
                    let snapshot =
                        store
                            .tasks
                            .rpc(CUSTOM, "tasks.get", json!({"taskId": task_id}))?;
                    (session, snapshot)
                }
                FollowUp::ReservedNew { task_id } => {
                    let task = submit_reserved(&session, &task_id)?;
                    (session, task)
                }
            }
        }
    };
    Ok(json!({"sessionId": session, "task": task}))
}

pub(super) fn runs(
    store: &AgentStore,
    parent: Option<u64>,
    session: Option<&str>,
) -> Result<Vec<Value>, String> {
    let session_limit = session;
    let records = store.workers.query(|db| {
        let mut q = db
            .prepare(
                "SELECT w.owner,w.role,w.session,m.parent,m.task
                 FROM worker_messages m
                 JOIN worker_threads w ON w.session=m.session
                 WHERE (?1 IS NULL OR m.parent=?1) AND (?2 IS NULL OR w.session=?2)
                 ORDER BY m.rowid DESC LIMIT 30",
            )
            .map_err(err)?;
        let rows = q
            .query_map(params![parent.map(|n| n as i64), session], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    })?;
    let task_ids = records
        .iter()
        .map(|(_, _, _, _, task_id)| task_id.clone())
        .collect::<Vec<_>>();
    let summaries = store.tasks.summaries_by_ids(&task_ids)?;

    let mut out = Vec::new();
    for (owner, role, session, parent, task_id) in records {
        let Some(meta) = summaries.get(&task_id) else {
            continue;
        };
        let mut task = meta.summary.clone();
        if session_limit.is_none() {
            task = json!({
                "id": task["id"],
                "status": task["status"],
                "title": task["title"],
                "step": task["progress"]["message"],
                "error": task["error"],
                "artifact": task["artifact"],
            });
        }
        let message = meta.message.as_deref().unwrap_or(&task_id);
        out.push(json!({
            "owner": owner,
            "role": role,
            "sessionId": session,
            "parent": parent,
            "task": task,
            "message": message.chars().take(400).collect::<String>(),
        }));
    }
    Ok(out)
}

fn status_priority(status: &str) -> u8 {
    match status {
        "waiting_input" => 0,
        "running" | "cancelling" => 1,
        "queued" => 2,
        _ => 3,
    }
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

    let (thread_rows, message_rows) = store.workers.query(|db| {
        let mut tq = db
            .prepare("SELECT session, role FROM worker_threads")
            .map_err(err)?;
        let threads = tq
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(err)?;

        let mut mq = db
            .prepare("SELECT rowid, session, task, parent FROM worker_messages ORDER BY rowid DESC")
            .map_err(err)?;
        let messages = mq
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                ))
            })
            .map_err(err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(err)?;
        Ok((threads, messages))
    })?;

    let task_ids = message_rows
        .iter()
        .map(|(_, _, task_id, _)| task_id.clone())
        .collect::<Vec<_>>();
    let summaries = store.tasks.summaries_by_ids(&task_ids)?;

    let mut best_by_session: BTreeMap<String, (u8, i64, Option<i64>, String)> = BTreeMap::new();
    for (rowid, session, task_id, parent) in message_rows {
        let Some(meta) = summaries.get(&task_id) else {
            continue;
        };
        let rank = status_priority(&meta.status);
        let replace = best_by_session
            .get(&session)
            .is_none_or(|(best_rank, best_rowid, _, _)| {
                rank < *best_rank || (rank == *best_rank && rowid > *best_rowid)
            });
        if replace {
            best_by_session.insert(session, (rank, rowid, parent, task_id));
        }
    }

    let mut links = BTreeMap::new();
    for (session, role) in thread_rows {
        let (parent, task_view) = match best_by_session.get(&session) {
            Some((_, _, parent, task_id)) => {
                let meta = &summaries[task_id];
                (
                    *parent,
                    Some(json!({
                        "status": meta.status,
                        "id": meta.id,
                        "step": meta.summary["progress"]["message"],
                        "artifact": meta.summary["artifact"],
                    })),
                )
            }
            None => (None, None),
        };
        links.insert(
            session,
            json!({"role": role, "parent": parent, "task": task_view}),
        );
    }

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
            let answered = store.workers.query(|db| {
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
    let selected_owner = optional_text(input, "owner");
    let mut items = catalog(store)?;
    items.retain(|owner, roles| {
        if selected_owner.is_some_and(|selected| selected != owner) {
            return false;
        }
        roles.retain(|role| {
            let searchable =
                format!("{owner} {} {} {}", role.id, role.name, role.description).to_lowercase();
            query
                .split_whitespace()
                .all(|word| searchable.contains(word))
        });
        !roles.is_empty()
    });
    Ok(json!(items))
}
