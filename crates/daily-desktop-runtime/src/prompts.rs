use crate::{
    agent::AgentStore,
    util::{random_hex, unix_timestamp, user_daily_dir},
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Prompt {
    id: String,
    title: String,
    summary: String,
    #[serde(default)]
    tags: Vec<String>,
    body: String,
    #[serde(default)]
    version: u64,
    #[serde(default)]
    plugin_id: Option<String>,
}

fn user_path() -> Result<std::path::PathBuf, String> {
    Ok(user_daily_dir()?.join("prompt-templates.sqlite3"))
}

fn user_db() -> Result<Connection, String> {
    let path = user_path()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        crate::fs_utils::restrict_to_owner(parent);
    }
    let db = Connection::open(&path).map_err(|e| e.to_string())?;
    crate::fs_utils::restrict_to_owner(&path);
    db.busy_timeout(Duration::from_secs(5))
        .map_err(|e| e.to_string())?;
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")
        .map_err(|e| e.to_string())?;
    initialize(&db)?;
    Ok(db)
}

fn initialize(db: &Connection) -> Result<(), String> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS prompts (id TEXT PRIMARY KEY, version INTEGER NOT NULL, data TEXT NOT NULL);")
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn limit_text(title: &str, summary: &str, tags: &[String], body: &str) -> Result<(), String> {
    if title.trim().is_empty()
        || title.len() > 256
        || summary.len() > 1024
        || tags.len() > 16
        || tags.iter().any(|tag| tag.len() > 80)
        || body.trim().is_empty()
        || body.len() > 16 * 1024
    {
        return Err("A prompt needs a title and body within the supported size limits.".into());
    }
    Ok(())
}

pub(crate) fn validate_plugin_prompt(
    prompt: &crate::plugins::PluginPromptContribution,
) -> Result<(), String> {
    limit_text(&prompt.title, &prompt.summary, &prompt.tags, &prompt.body)
}

fn plugin_prompts(store: &AgentStore) -> Result<Vec<Prompt>, String> {
    let state = store.state.lock().map_err(|e| e.to_string())?;
    Ok(state
        .plugins
        .installed_manifests()
        .into_iter()
        .filter(|plugin| plugin.enabled)
        .flat_map(|plugin| {
            plugin
                .contributes
                .prompts
                .unwrap_or_default()
                .into_iter()
                .map(move |p| Prompt {
                    id: format!("{}/{}", plugin.identifier, p.id),
                    title: p.title,
                    summary: p.summary,
                    tags: p.tags,
                    body: p.body,
                    version: 0,
                    plugin_id: Some(plugin.identifier.clone()),
                })
        })
        .collect())
}

fn load_user(db: &Connection, id: &str) -> Result<Option<Prompt>, String> {
    let data: Option<String> = db
        .query_row("SELECT data FROM prompts WHERE id=?", [id], |r| r.get(0))
        .optional()
        .map_err(|e| e.to_string())?;
    data.map(|data| serde_json::from_str(&data).map_err(|e| e.to_string()))
        .transpose()
}

pub(crate) fn all_personal_prompts() -> Result<Vec<(String, String, String, String)>, String> {
    let path = user_path()?;
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let db = user_db()?;
    let mut statement = db
        .prepare("SELECT data FROM prompts ORDER BY id")
        .map_err(|e| e.to_string())?;
    let rows = statement
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for row in rows {
        let data = row.map_err(|e| e.to_string())?;
        let prompt: Prompt = serde_json::from_str(&data).map_err(|e| e.to_string())?;
        out.push((prompt.id, prompt.title, prompt.summary, prompt.body));
    }
    Ok(out)
}

pub(crate) fn list(store: &AgentStore, input: Value) -> Result<Value, String> {
    let mut prompts = plugin_prompts(store)?;
    if user_path()?.is_file() {
        let db = user_db()?;
        let mut statement = db
            .prepare("SELECT data FROM prompts ORDER BY id")
            .map_err(|e| e.to_string())?;
        let rows = statement
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        for row in rows {
            let data = row.map_err(|e| e.to_string())?;
            prompts.push(serde_json::from_str(&data).map_err(|e| e.to_string())?);
        }
    }
    let query = input["query"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    prompts.sort_by_cached_key(|prompt| prompt.title.to_lowercase());
    Ok(json!(prompts.iter().filter(|p| {
        format!("{} {} {} {}", p.id, p.title, p.summary, p.tags.join(" ")).to_lowercase().contains(&query)
    }).take(250).map(|p| json!({
        "id":p.id,"title":p.title,"summary":p.summary,"tags":p.tags,"version":p.version,"pluginId":p.plugin_id
    })).collect::<Vec<_>>()))
}

pub(crate) fn get(store: &AgentStore, input: Value) -> Result<Value, String> {
    let id = input["id"].as_str().ok_or("Select a prompt template.")?;
    let prompt = if id.starts_with("personal-") {
        load_user(&user_db()?, id)?
    } else {
        plugin_prompts(store)?.into_iter().find(|p| p.id == id)
    }
    .ok_or("Prompt template is unavailable.")?;
    serde_json::to_value(prompt).map_err(|e| e.to_string())
}

pub(crate) fn save(_store: &AgentStore, input: Value) -> Result<Value, String> {
    save_personal(&user_db()?, input)
}

fn save_personal(db: &Connection, input: Value) -> Result<Value, String> {
    let mut prompt: Prompt = serde_json::from_value(input).map_err(|e| e.to_string())?;
    limit_text(&prompt.title, &prompt.summary, &prompt.tags, &prompt.body)?;
    let version = prompt.version;
    prompt.version = unix_timestamp().max(version.saturating_add(1));
    prompt.plugin_id = None;
    if prompt.id.is_empty() {
        prompt.id = format!("personal-{}", random_hex(8));
        db.execute(
            "INSERT INTO prompts VALUES(?,?,?)",
            params![prompt.id, prompt.version as i64, json!(prompt).to_string()],
        )
        .map_err(|e| e.to_string())?;
    } else {
        let changed = db
            .execute(
                "UPDATE prompts SET version=?, data=? WHERE id=? AND version=?",
                params![
                    prompt.version as i64,
                    json!(prompt).to_string(),
                    prompt.id,
                    version as i64
                ],
            )
            .map_err(|e| e.to_string())?;
        if changed != 1 {
            return Err("The template changed. Reload it before saving.".into());
        }
    }
    Ok(json!(prompt))
}

pub(crate) fn delete(_store: &AgentStore, input: Value) -> Result<Value, String> {
    delete_personal(&user_db()?, input)
}

fn delete_personal(db: &Connection, input: Value) -> Result<Value, String> {
    let id = input["id"].as_str().ok_or("Select a prompt template.")?;
    let version = input["version"]
        .as_u64()
        .ok_or("Missing template version.")?;
    let changed = db
        .execute(
            "DELETE FROM prompts WHERE id=? AND version=?",
            params![id, version as i64],
        )
        .map_err(|e| e.to_string())?;
    if changed != 1 {
        return Err("The template changed. Reload it before deleting.".into());
    }
    Ok(Value::Null)
}

pub(crate) fn tools(
    app: &crate::runtime::context::RuntimeContext,
) -> Vec<crate::agent::sdk::AgentTool> {
    use crate::agent::sdk::{AgentTool, AgentToolExecution, AgentToolResult};
    let store = app.state();
    let get_store = store.clone();
    vec![
        AgentTool::blocking("prompt.search", "Search prompt templates", "Find relevant domain instructions and methods. Search by task, topic or plugin.",
            json!({"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}), move |call, _| {
                let value = list(&store, call.input)?;
                Ok(AgentToolExecution::Completed(AgentToolResult::new(value.to_string())))
            }).parent_only(),
        AgentTool::blocking("prompt.get", "Read prompt template", "Load a specific technique or instructions before applying it or assigning it to a child agent.",
            json!({"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}), move |call, _| {
                let value = get(&get_store, call.input)?;
                Ok(AgentToolExecution::Completed(AgentToolResult::new(value.to_string())))
            }).parent_only(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn personal_template_copies_can_be_edited_and_deleted_by_revision() {
        let db = Connection::open_in_memory().unwrap();
        initialize(&db).unwrap();
        let original = save_personal(&db, json!({
            "id":"", "title":"审稿", "summary":"检查伏笔", "body":"引用原文。", "tags":["Writer"]
        })).unwrap();
        let mut edit = original.clone();
        edit["body"] = json!("给出章节及原文。");
        let updated = save_personal(&db, edit).unwrap();
        let id = original["id"].as_str().unwrap();
        assert_eq!(
            load_user(&db, id).unwrap().unwrap().body,
            "给出章节及原文。"
        );
        assert!(save_personal(&db, original.clone()).is_err());
        assert!(delete_personal(&db, original.clone()).is_err());
        delete_personal(&db, updated).unwrap();
        assert!(load_user(&db, id).unwrap().is_none());
    }
}
