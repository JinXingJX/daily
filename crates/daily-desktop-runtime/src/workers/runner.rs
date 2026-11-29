//! Background worker dispatcher, managed runner, Q&A delivery, and router inbox.

use super::*;
use std::collections::{BTreeSet, HashMap};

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
    let cursor = store.workers.query(|db| {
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
            let needs_tools = !store
                .state
                .lock()
                .map_err(err)?
                .plugins
                .manifest_for(owner)?
                .contributes
                .tools()
                .is_empty();
            if needs_tools {
                let ready = || {
                    store
                        .capability_handlers
                        .lock()
                        .map_err(err)
                        .map(|handlers| handlers.get(owner).is_some_and(|(_, ids)| !ids.is_empty()))
                };
                if !ready()? {
                    let _ = app.emit("worker://activate", json!({"pluginId":owner}));
                    tokio::time::timeout(Duration::from_secs(12), async {
                        while !ready()? {
                            tokio::time::sleep(Duration::from_millis(150)).await;
                        }
                        Ok::<_, String>(())
                    })
                    .await
                    .map_err(|_| {
                        "The Worker plugin tools did not start. Reload the plugin and continue the task."
                    })??;
                }
            }
        }
        let (session_id, cursor) = worker_session_id(&app, &claim)?;
        let get_turn = || {
            store.state.lock().map_err(err).map(|state| {
                state.session(session_id).and_then(|session| {
                    session
                        .turns
                        .iter()
                        .find(|turn| turn.worker_event == Some(cursor))
                        .cloned()
                })
            })
        };
        match get_turn()? {
            None => {
                let input = &claim["input"];
                start_router_turn(
                    &app,
                    store,
                    RunSessionTurnInput {
                        session_id,
                        request_id: None,
                        text: text(input, "message")?.into(),
                        images: Vec::new(),
                        object: serde_json::from_value(input["object"].clone()).map_err(err)?,
                        prompt_id: None,
                    },
                    Some(cursor),
                )?;
            }
            Some(turn) if matches!(turn.status, TurnStatus::Failed) => {
                let outcome = claim["resume"]["toolResult"]
                    .as_object()
                    .map(|value| json!(value));
                if outcome.is_none() && claim["checkpoint"]["capabilityCall"].is_string() {
                    return Err(
                        "The interrupted tool outcome must be resolved before continuing.".into(),
                    );
                }
                continue_turn(&app, store, session_id, turn.id, outcome)?;
            }
            Some(_) => {}
        }
        if let Some(turn) = get_turn()? {
            store.workers.transaction(|db| {
                db.execute(
                    "INSERT OR IGNORE INTO worker_agent_turns (session,turn,message) VALUES(?,?,?)",
                    params![session_id as i64, turn.id as i64, cursor],
                )
                .map(|_| ())
                .map_err(err)
            })?;
            let _ = app.emit(
                daily_app_protocol::events::EVENT_CAPABILITIES_CHANGED,
                json!({}),
            );
        }
        let mut heartbeat = tokio::time::interval(Duration::from_secs(3));
        loop {
            if let Some(turn) = get_turn()? {
                match turn.status {
                    TurnStatus::Completed => {
                        let cards =
                            crate::capabilities::runs(store, json!({"sessionId":session_id}))?;
                        let artifact = cards["runs"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .find(|run| run["turnId"] == turn.id && !run["artifact"].is_null())
                            .map(|run| run["artifact"].clone());
                        return Ok((
                            "completed",
                            json!({"text":turn.response,"artifact":artifact}),
                            Value::Null,
                        ));
                    }
                    TurnStatus::Failed => return Err(turn.response),
                    _ => {}
                }
                if let Some(call) = waiting_call(store, session_id, turn.id)? {
                    return Ok((
                        "waiting_input",
                        json!({"reason":"capability","pendingMessage":"Waiting for a plugin tool decision."}),
                        json!({"capabilityCall":call}),
                    ));
                }
                if let Some((id, question)) = pending_question(store, session_id, turn.id)? {
                    return Ok((
                        "waiting_input",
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
    }
    .await;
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
    let calls = store.capabilities.pending_calls_for_turn(session, turn)?;
    if calls.is_empty() {
        return Ok(None);
    }
    let task_ids = calls
        .iter()
        .filter_map(|(_, _, task)| task.clone())
        .collect::<Vec<_>>();
    let summaries = store.tasks.summaries_by_ids(&task_ids)?;
    for (id, status, task_id) in calls {
        let waiting_task = task_id
            .as_deref()
            .and_then(|tid| summaries.get(tid))
            .is_some_and(|meta| meta.status == "waiting_input");
        if status == "approval" || waiting_task {
            return Ok(Some(id));
        }
    }
    Ok(None)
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
    store.workers.transaction(|db| {
        let awaiting: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM worker_questions WHERE session=? AND turn=? AND delivered=0)",
                params![session as i64, turn as i64],
                |row| row.get(0),
            )
            .map_err(err)?;
        if awaiting {
            return Err("This Worker already has a pending question.".into());
        }
        db.execute(
            "INSERT INTO worker_questions(id,session,turn,question,provider_call) VALUES(?,?,?,?,?)",
            params![id, session as i64, turn as i64, question, provider_call.unwrap_or(&id)],
        )
        .map_err(err)?;
        Ok((id, question.into()))
    })
}

fn pending_question(
    store: &AgentStore,
    session: u64,
    turn: u64,
) -> Result<Option<(String, String)>, String> {
    store.workers.query(|db| {
        db.query_row(
            "SELECT id,question FROM worker_questions WHERE session=? AND turn=? AND delivered=0 AND answer IS NULL",
            params![session as i64, turn as i64],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(err)
    })
}

fn deliver_answers(app: &RuntimeContext) -> Result<(), String> {
    let store = &app.store;
    let candidates = store.workers.query(|db| {
        let mut query = db
            .prepare(
                "SELECT q.id,q.session,q.turn,q.provider_call,q.answer,m.task
                 FROM worker_questions q
                 JOIN worker_agent_turns a ON a.session=q.session AND a.turn=q.turn
                 JOIN worker_messages m ON m.rowid=a.message
                 WHERE q.answer IS NOT NULL AND q.delivered=0
                 ORDER BY q.rowid DESC
                 LIMIT 100",
            )
            .map_err(err)?;
        let rows = query
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)? as u64,
                    row.get::<_, i64>(2)? as u64,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })
            .map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    })?;
    if candidates.is_empty() {
        return Ok(());
    }
    let task_ids = candidates
        .iter()
        .map(|(_, _, _, _, _, task)| task.clone())
        .collect::<Vec<_>>();
    let summaries = store.tasks.summaries_by_ids(&task_ids)?;

    let mut stale_ids = Vec::new();
    for (id, session, turn, provider_call, answer, task) in candidates {
        let task_status = summaries.get(&task).map(|meta| meta.status.as_str());
        let Some(task_status) = task_status else {
            stale_ids.push(id);
            continue;
        };
        if matches!(task_status, "completed" | "failed" | "cancelled") {
            stale_ids.push(id);
            continue;
        }
        if !matches!(task_status, "waiting_input" | "running" | "interrupted") {
            continue;
        }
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
        if matches!(task_status, "waiting_input" | "interrupted") {
            store.tasks.rpc(
                CUSTOM,
                "tasks.resume_worker",
                json!({
                    "taskId": task,
                    "input": {"toolResult": {"questionId": id, "answer": answer}},
                }),
            )?;
        }
        store.workers.transaction(|db| {
            db.execute("UPDATE worker_questions SET delivered=1 WHERE id=?", [&id])
                .map(|_| ())
                .map_err(err)
        })?;
    }
    if !stale_ids.is_empty() {
        store.workers.transaction(|db| {
            for id in &stale_ids {
                db.execute("UPDATE worker_questions SET delivered=1 WHERE id=?", [id])
                    .map_err(err)?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

fn resume_workers(store: &AgentStore) -> Result<(), String> {
    let worker_tasks = store.tasks.tasks_for_worker_resume(CUSTOM, AGENT_KIND)?;
    if worker_tasks.is_empty() {
        return Ok(());
    }
    let task_ids = worker_tasks
        .iter()
        .map(|t| t.id.clone())
        .collect::<Vec<_>>();
    let task_to_turn: HashMap<String, (u64, u64)> = store.workers.query(|db| {
        let mut out = HashMap::new();
        for chunk in task_ids.chunks(200) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let sql = format!(
                "SELECT m.task, a.session, a.turn
                 FROM worker_messages m
                 JOIN worker_agent_turns a ON a.message=m.rowid
                 WHERE m.task IN ({placeholders})"
            );
            let mut stmt = db.prepare(&sql).map_err(err)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)? as u64,
                        row.get::<_, i64>(2)? as u64,
                    ))
                })
                .map_err(err)?;
            for row in rows {
                let (task, session, turn) = row.map_err(err)?;
                out.insert(task, (session, turn));
            }
        }
        Ok(out)
    })?;
    if task_to_turn.is_empty() {
        return Ok(());
    }
    let turns = task_to_turn.values().copied().collect::<Vec<_>>();
    let calls = store.capabilities.calls_for_turns(&turns)?;
    if calls.is_empty() {
        return Ok(());
    }
    let cap_task_ids = calls
        .iter()
        .filter_map(|call| call.task.clone())
        .collect::<Vec<_>>();
    let cap_summaries = store.tasks.summaries_by_ids(&cap_task_ids)?;

    let mut calls_by_turn: HashMap<(u64, u64), Vec<_>> = HashMap::new();
    for call in calls {
        calls_by_turn
            .entry((call.session, call.turn))
            .or_default()
            .push(call);
    }

    let mut seen = BTreeSet::new();
    for worker in worker_tasks {
        let Some(&turn_key) = task_to_turn.get(&worker.id) else {
            continue;
        };
        let Some(turn_calls) = calls_by_turn.get(&turn_key) else {
            continue;
        };
        for call in turn_calls {
            let cap_status = call
                .task
                .as_deref()
                .and_then(|tid| cap_summaries.get(tid))
                .map(|meta| meta.status.as_str());
            let resolved = call.status == "denied"
                || matches!(cap_status, Some("completed" | "failed" | "cancelled"));
            let matches_worker = worker.checkpoint_capability_call.as_deref()
                == Some(call.id.as_str())
                || (worker.status == "interrupted" && !call.delivered);
            if !resolved || !matches_worker || !seen.insert(worker.id.clone()) {
                continue;
            }
            let outcome = if let Some(task) = call.task.as_deref() {
                let detail = store
                    .tasks
                    .rpc(&call.owner, "tasks.get", json!({"taskId": task}))?;
                json!({
                    "callId": call.id,
                    "taskId": task,
                    "status": cap_status,
                    "result": detail["result"],
                    "error": detail["error"],
                })
            } else {
                json!({"callId": call.id, "status": call.status})
            };
            store.tasks.rpc(
                CUSTOM,
                "tasks.resume_worker",
                json!({
                    "taskId": worker.id,
                    "input": {"toolResult": outcome},
                }),
            )?;
            break;
        }
    }
    Ok(())
}

pub(super) fn sync_outbox(store: &AgentStore) -> Result<(), String> {
    let mut cursor: i64 = store.workers.query(|db| {
        db.query_row(
            "SELECT value FROM worker_meta WHERE key='task_event_cursor'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(err)?
        .and_then(|raw| raw.parse::<i64>().ok())
        .map_or(Ok(0), Ok)
    })?;
    loop {
        let events = store.tasks.receipt_events_since(CUSTOM, cursor)?;
        if events.is_empty() {
            return Ok(());
        }
        let batch_len = events.len();
        cursor = store.workers.transaction(|db| {
            let mut max_seq = cursor;
            for event in events {
                max_seq = max_seq.max(event.seq);
                let parent: Option<i64> = db
                    .query_row(
                        "SELECT parent FROM worker_messages WHERE task=? AND parent IS NOT NULL",
                        [&event.task_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(err)?;
                if let Some(parent) = parent {
                    db.execute(
                        "INSERT OR IGNORE INTO worker_outbox(cursor,task,parent,status,body) VALUES(?,?,?,?,?)",
                        params![event.seq, event.task_id, parent, event.status, event.body],
                    )
                    .map_err(err)?;
                }
            }
            db.execute(
                "INSERT OR REPLACE INTO worker_meta(key, value) VALUES('task_event_cursor', ?)",
                [max_seq.to_string()],
            )
            .map_err(err)?;
            Ok(max_seq)
        })?;
        if batch_len < 200 {
            return Ok(());
        }
    }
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
    store.workers.transaction(|db| {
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
    let pending = app.store.workers.query(|db| {
        let mut query = db
            .prepare(
                "SELECT cursor,session,payload,receipt FROM router_inbox r WHERE consumed=0
                 AND (?1 IS NULL OR session=?1)
                 AND cursor=(SELECT MIN(cursor) FROM router_inbox WHERE consumed=0 AND session=r.session)
                 ORDER BY cursor LIMIT 128",
            )
            .map_err(err)?;
        let rows = query
            .query_map([only_session.map(|id| id as i64)], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)? as u64,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                ))
            })
            .map_err(err)?;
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
        app.store.workers.transaction(|db| {
            db.execute("UPDATE router_inbox SET consumed=1 WHERE cursor=?", [cursor])
                .map_err(err)?;
            // Keep a bounded deduplication history for completed ingress. Pending events remain durable.
            db.execute(
                "DELETE FROM router_inbox WHERE consumed=1 AND session=?1 AND cursor < COALESCE((SELECT cursor FROM router_inbox WHERE consumed=1 AND session=?1 ORDER BY cursor DESC LIMIT 1 OFFSET 511),0)",
                [session as i64],
            )
            .map_err(err)?;
            Ok(())
        })?;
    }
    Ok(())
}

fn deliver(app: &RuntimeContext) -> Result<(), String> {
    sync_outbox(&app.store)?;
    let outbox = app.store.workers.query(|db| {
        let mut q = db
            .prepare(
                "SELECT cursor,task,parent,status,body FROM worker_outbox ORDER BY cursor LIMIT 128",
            )
            .map_err(err)?;
        let rows = q
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .map_err(err)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(err)
    })?;
    if !outbox.is_empty() {
        let task_ids = outbox
            .iter()
            .map(|(_, task_id, _, _, _)| task_id.clone())
            .collect::<Vec<_>>();
        let summaries = app.store.tasks.summaries_by_ids(&task_ids)?;
        app.store.workers.transaction(|db| {
            for (cursor, task_id, parent, status, body) in outbox {
                let title = summaries
                    .get(&task_id)
                    .and_then(|meta| meta.summary["title"].as_str())
                    .unwrap_or(&task_id);
                let text = format!(
                    "[Daily Worker receipt]\nTask {task_id} ({title})\nStatus: {status}\nResult: {body}"
                );
                let payload = json!({"sessionId": parent, "text": text}).to_string();
                db.execute(
                    "INSERT OR IGNORE INTO router_inbox(session,source,payload,receipt) VALUES(?,?,?,?)",
                    params![parent, format!("worker:{cursor}"), payload, cursor],
                )
                .map_err(err)?;
                db.execute("DELETE FROM worker_outbox WHERE cursor=?", [cursor])
                    .map_err(err)?;
            }
            Ok(())
        })?;
    }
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
    let registered = app.store.workers.query(|db| {
        db.query_row(
            "SELECT a.session,a.turn FROM worker_agent_turns a JOIN worker_messages m ON m.rowid=a.message WHERE m.task=?",
            [task],
            |row| Ok((row.get::<_, i64>(0)? as u64, row.get::<_, i64>(1)? as u64)),
        )
        .optional()
        .map_err(err)
    })?;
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
