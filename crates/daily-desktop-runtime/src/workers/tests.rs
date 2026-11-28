use super::threads::find_workers;
use super::{err, register, send, AgentStore, KIND};
use crate::runtime::DailyRuntime;
use serde_json::{json, Value};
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
    let duplicate = send(
        store,
        None,
        json!({"owner":OWNER,"sessionId":first["sessionId"],"message":"yes","requestKey":"answer"}),
    )
    .unwrap();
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
