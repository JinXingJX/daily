//! Workspace routing. A worker conversation owns its transcript; the task queue owns attempts.

mod catalog;
mod runner;
#[cfg(test)]
mod tests;
mod threads;

pub(crate) use catalog::{directory, get_runtime, register, set_runtime};
pub(crate) use runner::{
    ask_user, enqueue_message, question_schema, start_dispatcher, workspace_task,
};
pub(crate) use threads::{
    open_view_thread, plugin_send, plugin_thread, send, session, submit_plugin_task, threads,
};

use self::threads::{find_workers, runs};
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
