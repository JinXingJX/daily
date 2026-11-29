use super::threads::find_workers;
use super::{err, send, AgentStore, AGENT_KIND, CUSTOM, PLUGIN_AGENT_ROLE};
use crate::plugins::InstallLocalDevPluginInput;
use crate::runtime::DailyRuntime;
use serde_json::{json, Value};

const OWNER: &str = "demo.notes_worker";

fn setup() -> DailyRuntime {
    let rt = DailyRuntime::test_runtime();
    let plugin_dir = rt.project_root().join("demo-notes-worker");
    let manifest_dir = plugin_dir.join(".daily-plugin");
    std::fs::create_dir_all(&manifest_dir).unwrap();
    let manifest_path = manifest_dir.join("plugin.json");
    std::fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&json!({
            "identifier": OWNER,
            "name": "Notes Worker",
            "version": "1.0.0",
            "description": "Edit project notes",
            "entry": "index.js",
            "contributes": {
                "tools": [
                    {
                        "id": "edit_note",
                        "title": "Edit Note",
                        "description": "Update a project note",
                        "effect": "write",
                        "inputSchema": {
                            "type": "object",
                            "properties": { "noteId": { "type": "string" } },
                            "required": ["noteId"]
                        }
                    }
                ]
            }
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(manifest_dir.join("index.js"), "export default {};").unwrap();
    rt.store()
        .state
        .lock()
        .unwrap()
        .install_local_dev_plugin(InstallLocalDevPluginInput {
            manifest_path: manifest_path.display().to_string(),
        })
        .unwrap();
    rt
}

fn submit(store: &AgentStore, parent: Option<u64>, scope: &str, message: &str) -> Value {
    send(
        store,
        parent,
        json!({"owner":OWNER,"role":PLUGIN_AGENT_ROLE,"scope":scope,"message":message}),
    )
    .unwrap()
}

#[test]
fn directory_search_accepts_blank_optional_fields_and_multiple_keywords() {
    let rt = setup();
    let input = json!({"query":"project EDIT","owner":"","sessionId":" "});
    let result = find_workers(rt.store(), 1, &input).unwrap();
    assert_eq!(result[OWNER][0]["id"], PLUGIN_AGENT_ROLE);
    assert_eq!(result[OWNER][0]["name"], "Notes Worker");

    let input = json!({"owner":OWNER,"sessionId":"unrelated"});
    assert_eq!(
        find_workers(rt.store(), 1, &input).unwrap_err(),
        "Unrelated worker session."
    );
    let _ = std::fs::remove_dir_all(rt.project_root());
}

#[test]
fn scoped_messages_queue_and_wake_only_their_parent() {
    let rt = setup();
    let store = rt.store();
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
            .rpc(CUSTOM, "tasks.claim", json!({"kinds":[AGENT_KIND]}))
            .unwrap()
    };
    let running = claim();
    assert_eq!(running["task"]["id"], first["task"]["id"]);
    assert!(claim().is_null());
    let independent = submit(store, None, "a", "timer");
    assert_ne!(independent["sessionId"], first["sessionId"]);
    assert_eq!(claim()["task"]["id"], independent["task"]["id"]);

    let replay = send(
        store,
        Some(1),
        json!({"owner":OWNER,"sessionId":first["sessionId"],"message":"three","requestKey":"dedupe-key"}),
    )
    .unwrap();
    let duplicate = send(
        store,
        Some(1),
        json!({"owner":OWNER,"sessionId":first["sessionId"],"message":"three","requestKey":"dedupe-key"}),
    )
    .unwrap();
    assert_eq!(duplicate["task"]["id"], replay["task"]["id"]);

    let finish = |task: &Value, status: &str| {
        store
            .tasks
            .rpc(
                CUSTOM,
                "tasks.finish",
                json!({"taskId":task["task"]["id"],"leaseToken":task["leaseToken"],"status":status,"result":"hello"}),
            )
            .unwrap()
    };
    finish(&running, "completed");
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
    assert_eq!(count, 1);
    let _ = std::fs::remove_dir_all(rt.project_root());
}
