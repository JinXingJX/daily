use super::*;
use crate::capabilities::{self, CapabilityDispatch, ObjectRef};
use crate::plugins::InstallLocalDevPluginInput;
use crate::runtime::DailyRuntime;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn install_test_plugin(runtime: &DailyRuntime) -> String {
    let plugin_dir = runtime.project_root().join("mcp-demo-plugin");
    let manifest_dir = plugin_dir.join(".daily-plugin");
    std::fs::create_dir_all(&manifest_dir).unwrap();
    let manifest_path = manifest_dir.join("plugin.json");
    std::fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&json!({
            "identifier": "demo.notes",
            "name": "Demo Notes",
            "version": "1.0.0",
            "description": "Notes test plugin",
            "entry": "index.js",
            "contributes": {
                "tools": [
                    {
                        "id": "list_notes",
                        "title": "List notes",
                        "description": "Return all saved notes",
                        "effect": "read",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "tag": { "type": "string" }
                            }
                        }
                    },
                    {
                        "id": "save_note",
                        "title": "Save note",
                        "description": "Save a note",
                        "effect": "write",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "text": { "type": "string" }
                            },
                            "required": ["text"]
                        }
                    },
                    {
                        "id": "update_note",
                        "title": "Update note",
                        "description": "Save changes to the assigned note",
                        "effect": "write",
                        "targetKind": "note",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "target": {
                                    "type": "object",
                                    "properties": {
                                        "pluginId": {"type": "string"},
                                        "kind": {"type": "string"},
                                        "id": {"type": "string"}
                                    },
                                    "required": ["pluginId", "kind", "id"]
                                },
                                "text": {"type": "string"}
                            },
                            "required": ["target", "text"]
                        }
                    }
                ]
            }
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(manifest_dir.join("index.js"), "export default {};").unwrap();
    runtime
        .store()
        .state
        .lock()
        .unwrap()
        .install_local_dev_plugin(InstallLocalDevPluginInput {
            manifest_path: manifest_path.display().to_string(),
            dev_url: None,
        })
        .unwrap();
    capabilities::ready(
        runtime.store(),
        "demo.notes",
        json!({"token": "tok-1", "tools": ["list_notes", "save_note", "update_note"]}),
    )
    .unwrap();
    "demo.notes".into()
}

#[tokio::test]
async fn native_and_acp_worker_tools_share_schema_object_scope_and_approval() {
    use daily_agent_core::{AgentToolCall, AgentToolExecution, ToolInvocation};

    let runtime = DailyRuntime::test_runtime();
    let plugin_id = install_test_plugin(&runtime);
    let turn_id = runtime
        .store()
        .state
        .lock()
        .unwrap()
        .queue_turn(1, "Update one note", vec![])
        .unwrap();
    let assigned = ObjectRef {
        plugin_id: plugin_id.clone(),
        kind: "note".into(),
        id: "note-1".into(),
    };
    let mut scope = McpTurnScope::new(
        1,
        turn_id,
        vec![plugin_id.clone()],
        Some(assigned.clone()),
        runtime.project_root().to_path_buf(),
        true,
        watch::channel(false).0,
    );
    scope.worker = true;
    scope.start_prompt();
    let native = capabilities::tools(
        &runtime.handle,
        1,
        turn_id,
        &scope.allowed_plugin_ids,
        true,
        Some(&assigned),
    )
    .into_iter()
    .find(|tool| tool.id == "plugin.demo.notes.update_note")
    .unwrap();
    let mcp = build_tool_list(&runtime.handle, &scope);
    let definition = mcp
        .iter()
        .find(|tool| tool["name"] == "daily__demo_notes__update_note")
        .unwrap();
    assert_eq!(definition["inputSchema"], native.input_schema);

    let spec = capabilities::list_plugin_tools(
        runtime.store(),
        &scope.allowed_plugin_ids,
        scope.expected_object(),
    )
    .into_iter()
    .find(|spec| spec.tool.id == "update_note")
    .unwrap();
    let native_call = |input: Value| AgentToolCall {
        tool_id: native.id.clone(),
        rationale: String::new(),
        input,
        invocation: Some(ToolInvocation {
            run_id: "native-run".into(),
            call_id: "native-call".into(),
            ply: 1,
            index: 0,
        }),
        delegated_scope: None,
    };
    let unassigned = ObjectRef {
        id: "note-2".into(),
        ..assigned.clone()
    };
    for input in [
        json!({"target": unassigned, "text": "Outside the scope"}),
        json!({"target": assigned}),
    ] {
        let native_error = native
            .execute(native_call(input.clone()))
            .await
            .err()
            .unwrap();
        let acp_error =
            capabilities::invoke_for_mcp(&runtime.handle, &spec, input, &scope).unwrap_err();
        assert_eq!(native_error, acp_error);
    }

    let input = json!({"target": assigned, "text": "Approved text"});
    assert!(matches!(
        native.execute(native_call(input.clone())).await.unwrap(),
        AgentToolExecution::Pending(_)
    ));
    assert!(matches!(
        capabilities::invoke_for_mcp(&runtime.handle, &spec, input, &scope).unwrap(),
        CapabilityDispatch::AwaitCall { .. }
    ));
    let runs = capabilities::runs(runtime.store(), json!({"sessionId":1})).unwrap();
    let runs = runs["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2);
    assert!(runs
        .iter()
        .all(|run| run["status"] == "approval" && run["taskId"].is_null()));
    runtime.shutdown();
    let _ = std::fs::remove_dir_all(runtime.project_root());
}

#[tokio::test]
async fn http_mcp_server_enforces_host_and_bearer_auth_and_runs_plugin_tool() {
    let runtime = DailyRuntime::test_runtime();
    let plugin_id = install_test_plugin(&runtime);
    let url = runtime
        .store()
        .mcp
        .ensure_started(&runtime.handle)
        .await
        .unwrap();
    let turn = runtime
        .store()
        .state
        .lock()
        .unwrap()
        .queue_turn(1, "Find notes", vec![])
        .unwrap();
    let scope = McpTurnScope::new(
        1,
        turn,
        vec![plugin_id.clone()],
        None,
        runtime.project_root().to_path_buf(),
        true,
        watch::channel(false).0,
    );
    scope.start_prompt();
    let registration = runtime.store().mcp.register_turn(scope).unwrap();
    let token = registration.token.clone();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let unauth = client
        .post(&url)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status().as_u16(), 401);

    let parsed_port: u16 = url
        .trim_start_matches("http://127.0.0.1:")
        .trim_end_matches("/mcp")
        .parse()
        .unwrap();
    let mut raw = TcpStream::connect(("127.0.0.1", parsed_port))
        .await
        .unwrap();
    raw.write_all(
        format!(
            "POST /mcp HTTP/1.1\r\nHost: evil.example:{parsed_port}\r\nAuthorization: Bearer {token}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    let mut resp_bytes = Vec::new();
    raw.read_to_end(&mut resp_bytes).await.unwrap();
    let resp_text = String::from_utf8_lossy(&resp_bytes);
    assert!(resp_text.starts_with("HTTP/1.1 403"));

    let init: Value = client
        .post(&url)
        .header("Authorization", format!("Bearer {token}"))
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(init["result"]["serverInfo"]["name"], "daily");

    let list: Value = client
        .post(&url)
        .header("Authorization", format!("Bearer {token}"))
        .json(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tool_names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(tool_names.contains(&"daily__get_context"));
    assert!(tool_names.contains(&"daily__demo_notes__list_notes"));

    let worker_store = runtime.handle.store.clone();
    let worker = tokio::spawn(async move {
        for _ in 0..40 {
            let claim = worker_store
                .tasks
                .rpc(
                    "demo.notes",
                    "tasks.claim",
                    json!({"kinds":["daily.capability"]}),
                )
                .unwrap();
            if !claim.is_null() {
                worker_store
                    .tasks
                    .rpc(
                        "demo.notes",
                        "tasks.finish",
                        json!({
                            "taskId": claim["task"]["id"],
                            "leaseToken": claim["leaseToken"],
                            "status": "completed",
                            "result": {"notes": ["alpha", "beta"]}
                        }),
                    )
                    .unwrap();
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("Plugin task was never queued");
    });

    let call: Value = client
        .post(&url)
        .header("Authorization", format!("Bearer {token}"))
        .json(&json!({
            "jsonrpc":"2.0",
            "id":3,
            "method":"tools/call",
            "params":{"name":"daily__demo_notes__list_notes","arguments":{"tag":"work"}}
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    worker.await.unwrap();
    assert_eq!(call["result"]["isError"], false);
    assert!(call["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("alpha"));

    drop(registration);
    let expired = client
        .post(&url)
        .bearer_auth(&token)
        .json(&json!({"jsonrpc":"2.0","id":4,"method":"tools/list"}))
        .send()
        .await
        .unwrap();
    assert_eq!(expired.status().as_u16(), 401);
    runtime.store().mcp.shutdown();
    let _ = std::fs::remove_dir_all(runtime.project_root());
}

#[tokio::test]
async fn confines_tools_approvals_and_task_results_to_their_scope() {
    let runtime = DailyRuntime::test_runtime();
    let plugin_id = install_test_plugin(&runtime);
    let turn = runtime
        .store()
        .state
        .lock()
        .unwrap()
        .queue_turn(1, "Keep these notes", vec![])
        .unwrap();
    let scope = |plugins| {
        let scope = McpTurnScope::new(
            1,
            turn,
            plugins,
            None,
            runtime.project_root().to_path_buf(),
            true,
            watch::channel(false).0,
        );
        scope.start_prompt();
        scope
    };
    let unmounted = scope(vec![]);
    let mounted = runtime
        .store()
        .mcp
        .register_turn(scope(vec![plugin_id.clone()]))
        .unwrap();
    let request = |id, text| {
        json!({
            "jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":"daily__demo_notes__save_note","arguments":{"text":text}}
        })
    };
    let denied = handle_jsonrpc_message(&runtime.handle, &unmounted, request(1, "Unavailable"))
        .await
        .unwrap();
    assert_eq!(denied["error"]["code"], -32602);
    let list = build_tool_list(&runtime.handle, &unmounted);
    assert!(!list
        .iter()
        .any(|tool| tool["name"] == "daily__demo_notes__save_note"));

    let run_call = |id, text: &'static str| {
        let app = runtime.handle.clone();
        let scope = mounted.scope.clone();
        let message = request(id, text);
        tokio::spawn(async move { handle_jsonrpc_message(&app, &scope, message).await.unwrap() })
    };
    let pending_id = || async {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let runs = capabilities::runs(runtime.store(), json!({"sessionId":1})).unwrap();
                if let Some(id) = runs["runs"].as_array().unwrap().iter().find_map(|run| {
                    let id = run["id"].as_str()?;
                    (run["status"] == "approval").then(|| id.to_owned())
                }) {
                    return id;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap()
    };

    let first = run_call(2, "First note");
    let first_id = pending_id().await;
    capabilities::decide(&runtime.handle, json!({"id":first_id,"allow":true})).unwrap();
    let claim = runtime
        .store()
        .tasks
        .rpc(
            &plugin_id,
            "tasks.claim",
            json!({"kinds":["daily.capability"]}),
        )
        .unwrap();
    let task_id = claim["task"]["id"].as_str().unwrap();
    let allowed = vec![plugin_id.clone()];
    assert!(capabilities::get_task_status(runtime.store(), 1, &allowed, task_id).is_ok());
    assert!(capabilities::get_task_status(runtime.store(), 2, &allowed, task_id).is_err());
    assert!(capabilities::get_task_status(runtime.store(), 1, &[], task_id).is_err());
    runtime
        .store()
        .tasks
        .rpc(
            &plugin_id,
            "tasks.finish",
            json!({
                "taskId":task_id,"leaseToken":claim["leaseToken"],"status":"completed","result":{"saved":true}
            }),
        )
        .unwrap();
    assert_eq!(first.await.unwrap()["result"]["isError"], false);

    let second = run_call(3, "Different content");
    let second_id = pending_id().await;
    mounted.scope.closed.send_replace(true);
    assert!(capabilities::decide(&runtime.handle, json!({"id":second_id,"allow":true})).is_err());
    assert_eq!(second.await.unwrap()["result"]["isError"], true);
    let late = handle_jsonrpc_message(&runtime.handle, &mounted.scope, request(4, "Too late"))
        .await
        .unwrap();
    assert_eq!(late["result"]["isError"], true);
    let no_new_task = runtime
        .store()
        .tasks
        .rpc(
            &plugin_id,
            "tasks.claim",
            json!({"kinds":["daily.capability"]}),
        )
        .unwrap();
    assert!(no_new_task.is_null());
}
