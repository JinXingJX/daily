use super::runner::sync_outbox;
use super::threads::find_workers;
use super::{err, send, AgentStore, WorkerStore, AGENT_KIND, CUSTOM, PLUGIN_AGENT_ROLE};
use crate::capabilities::CapabilityStore;
use crate::db::open_workspace_sqlite;
use crate::plugins::InstallLocalDevPluginInput;
use crate::runtime::DailyRuntime;
use crate::tasks::TaskStore;
use rusqlite::params;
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
    sync_outbox(store).unwrap();
    let count = store
        .workers
        .query(|db| {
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

#[test]
fn legacy_monolithic_tasks_sqlite_migrates_idempotently_into_domain_databases() {
    let root = std::env::temp_dir().join(format!(
        "daily-db-split-migration-{}",
        crate::util::unique_stamp()
    ));
    std::fs::create_dir_all(&root).unwrap();

    // Seed a legacy monolithic .daily/tasks.sqlite3 containing worker & capability tables.
    {
        let legacy = open_workspace_sqlite(&root, ".daily/tasks.sqlite3", true).unwrap();
        legacy
            .execute_batch(
                "CREATE TABLE worker_requests (owner TEXT NOT NULL, key TEXT NOT NULL, request TEXT NOT NULL, session TEXT NOT NULL, task TEXT NOT NULL, PRIMARY KEY(owner,key));
                 CREATE TABLE worker_outbox (cursor INTEGER PRIMARY KEY, task TEXT NOT NULL, parent INTEGER NOT NULL, status TEXT NOT NULL, body TEXT NOT NULL);
                 CREATE TABLE router_inbox (cursor INTEGER PRIMARY KEY AUTOINCREMENT, session INTEGER NOT NULL, source TEXT NOT NULL, payload TEXT NOT NULL, receipt INTEGER, consumed INTEGER NOT NULL DEFAULT 0, UNIQUE(session,source));
                 CREATE TABLE worker_manual_threads (session TEXT PRIMARY KEY);
                 CREATE TABLE worker_runtime (owner TEXT PRIMARY KEY, config TEXT NOT NULL);
                 CREATE TABLE worker_threads (session TEXT PRIMARY KEY, owner TEXT NOT NULL, role TEXT NOT NULL, scope TEXT NOT NULL);
                 CREATE TABLE worker_view_threads (session TEXT PRIMARY KEY, owner TEXT NOT NULL, object TEXT NOT NULL, source INTEGER NOT NULL, UNIQUE(owner,object,source));
                 CREATE TABLE worker_messages (task TEXT PRIMARY KEY, session TEXT NOT NULL, parent INTEGER, origin_turn INTEGER);
                 CREATE TABLE worker_agent_turns (session INTEGER NOT NULL, turn INTEGER NOT NULL, message INTEGER NOT NULL UNIQUE, PRIMARY KEY(session,turn));
                 CREATE TABLE worker_questions (id TEXT PRIMARY KEY, session INTEGER NOT NULL, turn INTEGER NOT NULL, question TEXT NOT NULL, provider_call TEXT NOT NULL, answer TEXT, delivered INTEGER NOT NULL DEFAULT 0);
                 CREATE TABLE capability_calls (id TEXT PRIMARY KEY, session INTEGER NOT NULL, turn INTEGER NOT NULL, owner TEXT NOT NULL, payload TEXT NOT NULL, task TEXT, status TEXT NOT NULL, delivered INTEGER NOT NULL DEFAULT 0);
                 CREATE TABLE capability_focus (session INTEGER PRIMARY KEY, object TEXT NOT NULL, after_turn INTEGER NOT NULL, updated INTEGER NOT NULL);
                 CREATE TABLE tasks (id TEXT PRIMARY KEY, plugin_id TEXT NOT NULL, request_key TEXT NOT NULL, data TEXT NOT NULL, summary TEXT NOT NULL, UNIQUE(plugin_id, request_key));
                 CREATE TABLE task_events (seq INTEGER PRIMARY KEY AUTOINCREMENT, plugin_id TEXT NOT NULL, task_id TEXT NOT NULL, snapshot TEXT NOT NULL);
                 CREATE TABLE task_operations (task_id TEXT NOT NULL, operation_key TEXT NOT NULL, method TEXT NOT NULL, payload TEXT NOT NULL, status TEXT NOT NULL, result TEXT, error TEXT, attempt INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(task_id, operation_key));
                 PRAGMA user_version=1;",
            )
            .unwrap();
        legacy
            .execute(
                "INSERT INTO worker_threads VALUES('sess-1','demo.notes','agent','workspace')",
                [],
            )
            .unwrap();
        // Insert with explicit non-1 rowid to verify rowid preservation for worker_agent_turns.message.
        legacy
            .execute(
                "INSERT INTO worker_messages(rowid,task,session,parent,origin_turn) VALUES(42,'task-1','sess-1',1,7)",
                [],
            )
            .unwrap();
        legacy
            .execute(
                "INSERT INTO worker_agent_turns(session,turn,message) VALUES(2,1,42)",
                [],
            )
            .unwrap();
        legacy
            .execute(
                "INSERT INTO worker_runtime VALUES('demo.notes','{\"harnessId\":\"codex-acp\",\"model\":\"gpt-5\"}')",
                [],
            )
            .unwrap();
        legacy
            .execute(
                "INSERT INTO worker_outbox VALUES(5,'task-1',1,'completed','done')",
                [],
            )
            .unwrap();
        legacy
            .execute(
                "INSERT INTO router_inbox(cursor,session,source,payload,receipt,consumed) VALUES(9,1,'worker:5','{}',5,0)",
                [],
            )
            .unwrap();
        legacy
            .execute(
                "INSERT INTO task_events(seq,plugin_id,task_id,snapshot) VALUES(5,?,'task-1','{\"status\":\"completed\"}')",
                [CUSTOM],
            )
            .unwrap();
        legacy
            .execute(
                "INSERT INTO capability_calls(rowid,id,session,turn,owner,payload,task,status,delivered) VALUES(13,'cap-1',2,1,'demo.notes','{}','task-cap','queued',0)",
                [],
            )
            .unwrap();
        legacy
            .execute(
                "INSERT INTO capability_focus VALUES(1,'{\"pluginId\":\"demo.notes\",\"kind\":\"note\",\"id\":\"n1\"}',3,999)",
                [],
            )
            .unwrap();
    }

    // Open domain stores in canonical startup order.
    let workers = WorkerStore::open(&root).unwrap();
    let capabilities = CapabilityStore::open(&root).unwrap();
    let _tasks = TaskStore::open(&root).unwrap();

    // Verify migrated rows and preserved rowid linkage.
    assert_eq!(
        workers.task_for_agent_turn(2, 1).unwrap().as_deref(),
        Some("task-1")
    );
    assert_eq!(
        workers
            .delegated_turns_for_parent(1)
            .unwrap()
            .get(&(2, 1))
            .copied(),
        Some(7)
    );
    let outbox_count: i64 = workers
        .query(|db| {
            db.query_row("SELECT count(*) FROM worker_outbox", [], |r| r.get(0))
                .map_err(err)
        })
        .unwrap();
    assert_eq!(outbox_count, 1);
    let cursor_meta: String = workers
        .query(|db| {
            db.query_row(
                "SELECT value FROM worker_meta WHERE key='task_event_cursor'",
                [],
                |r| r.get(0),
            )
            .map_err(err)
        })
        .unwrap();
    assert_eq!(cursor_meta, "5");
    assert_eq!(capabilities.pending_calls_for_turn(2, 1).unwrap().len(), 1);
    assert!(capabilities.has_task_for_session("task-cap", 2).unwrap());

    // Re-opening must be idempotent and never duplicate rows.
    drop(workers);
    drop(capabilities);
    let workers_again = WorkerStore::open(&root).unwrap();
    let capabilities_again = CapabilityStore::open(&root).unwrap();
    let outbox_again: i64 = workers_again
        .query(|db| {
            db.query_row("SELECT count(*) FROM worker_outbox", [], |r| r.get(0))
                .map_err(err)
        })
        .unwrap();
    assert_eq!(outbox_again, 1);
    assert_eq!(
        capabilities_again
            .pending_calls_for_turn(2, 1)
            .unwrap()
            .len(),
        1
    );

    // Fresh workspace databases must contain strictly their own domain tables and no capability_grants.
    let fresh_root = std::env::temp_dir().join(format!(
        "daily-db-split-fresh-{}",
        crate::util::unique_stamp()
    ));
    std::fs::create_dir_all(&fresh_root).unwrap();
    let _w = WorkerStore::open(&fresh_root).unwrap();
    let _c = CapabilityStore::open(&fresh_root).unwrap();
    let _t = TaskStore::open(&fresh_root).unwrap();
    for (db_rel, forbidden) in [
        (
            ".daily/tasks.sqlite3",
            vec![
                "worker_threads",
                "worker_messages",
                "capability_calls",
                "capability_grants",
            ],
        ),
        (
            ".daily/workers.sqlite3",
            vec!["tasks", "capability_calls", "capability_grants"],
        ),
        (
            ".daily/capabilities.sqlite3",
            vec!["tasks", "worker_threads", "capability_grants"],
        ),
    ] {
        let conn = open_workspace_sqlite(&fresh_root, db_rel, false).unwrap();
        for table in forbidden {
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)",
                    params![table],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(!exists, "{db_rel} must not contain table {table}");
        }
    }

    let _ = std::fs::remove_dir_all(root);
    let _ = std::fs::remove_dir_all(fresh_root);
}
