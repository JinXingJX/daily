use daily_app_protocol::{
    read_protocol_frame, FrameRead, OutgoingFrame, RequestFrame, MAX_FRAME_BYTES, PROTOCOL_VERSION,
};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const DEADLINE: Duration = Duration::from_secs(30);
static NEXT_WORKSPACE: AtomicUsize = AtomicUsize::new(0);

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = NEXT_WORKSPACE.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "Daily test 中文 {}-{timestamp}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir(&root).unwrap();
        Self(root.canonicalize().unwrap())
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Client {
    process: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Client {
    async fn start(workspace: &Path, settings: &Path) -> Self {
        Self::start_with_args(workspace, settings, &[]).await
    }

    async fn start_with_args(workspace: &Path, settings: &Path, args: &[&str]) -> Self {
        let executable = std::env::var_os("DAILY_TEST_SIDECAR")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_daily-app-server").into());
        let mut process = Command::new(executable)
            .args(args)
            .arg("--project-root")
            .arg(workspace)
            .env("DAILY_USER_SETTINGS_DIR", settings)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let input = process.stdin.take().unwrap();
        let output = BufReader::new(process.stdout.take().unwrap());
        let mut client = Self {
            process,
            input,
            output,
        };
        match client.read().await {
            OutgoingFrame::Ready {
                protocol_version,
                workspace_root,
            } => {
                assert_eq!(protocol_version, PROTOCOL_VERSION);
                assert_eq!(
                    Path::new(&workspace_root).canonicalize().unwrap(),
                    workspace
                );
            }
            message => panic!("Unexpected handshake: {message:?}"),
        }
        client
    }

    async fn send(&mut self, id: u64, method: &str, params: Value) {
        let request = RequestFrame {
            kind: "request".into(),
            protocol_version: PROTOCOL_VERSION,
            id: json!(id),
            method: method.into(),
            params,
        };
        let mut line = serde_json::to_vec(&request).unwrap();
        line.push(b'\n');
        self.input.write_all(&line).await.unwrap();
    }

    async fn read(&mut self) -> OutgoingFrame {
        let mut buf = Vec::new();
        let frame = read_protocol_frame(&mut self.output, &mut buf, MAX_FRAME_BYTES)
            .await
            .unwrap();
        assert_eq!(frame, FrameRead::Complete);
        serde_json::from_slice(&buf).unwrap()
    }

    async fn call(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
    ) -> (Value, Vec<(String, Value)>) {
        self.send(id, method, params).await;
        let mut events = Vec::new();
        loop {
            match self.read().await {
                OutgoingFrame::Response {
                    id: reply,
                    ok: true,
                    result,
                    ..
                } if reply == id => {
                    return (result.unwrap_or(Value::Null), events);
                }
                OutgoingFrame::Event { event, payload } => events.push((event, payload)),
                frame => panic!("{method} returned an unexpected frame: {frame:?}"),
            }
        }
    }

    async fn shutdown(mut self) {
        self.send(100, "shutdown", json!({})).await;
        loop {
            match self.read().await {
                OutgoingFrame::Response { id, ok: true, .. } if id == 100 => break,
                OutgoingFrame::Event { .. } => continue,
                frame => panic!("Unexpected shutdown frame {frame:?}"),
            }
        }
        assert!(self.process.wait().await.unwrap().success());
    }
}

#[tokio::test]
async fn desktop_protocol_reports_correlated_responses_events_and_persisted_sessions() {
    tokio::time::timeout(DEADLINE, async {
        let root = Workspace::new();
        let settings = root.0.join("settings");
        let mut client = Client::start(&root.0, &settings).await;
        client.send(1, "get_workspace_snapshot", json!({})).await;
        client.send(2, "missing_command", json!({})).await;
        client
            .send(3, "open_session", json!({"input": {"sessionId": "bad-id"}}))
            .await;

        let mut root_id = None;
        let mut replies = [false; 3];
        while !replies.iter().all(|received| *received) {
            match client.read().await {
                OutgoingFrame::Response {
                    id,
                    ok,
                    result,
                    error,
                } => {
                    let id = id.as_u64().unwrap();
                    match id {
                        1 => {
                            assert!(ok);
                            let snapshot = result.unwrap();
                            assert_eq!(snapshot["revision"], 0);
                            root_id = snapshot["workspace"]["rootId"].as_u64();
                        }
                        2 => assert_eq!(error.unwrap().code, "unknown_command"),
                        3 => assert_eq!(error.unwrap().code, "invalid_params"),
                        _ => panic!("Unexpected response ID {id}"),
                    }
                    assert!(!std::mem::replace(&mut replies[id as usize - 1], true));
                }
                OutgoingFrame::Event { .. } => continue,
                frame => panic!("Unexpected frame {frame:?}"),
            }
        }

        client.send(4, "create_workspace_node", json!({"input": {
            "parentId": root_id.unwrap(), "kind": "session", "name": "Native session 原生会话"
        }})).await;
        let (mut changed, mut saved) = (false, false);
        while !changed || !saved {
            match client.read().await {
                OutgoingFrame::Event { event, payload } if event == "app://state" => {
                    if contains_session(&payload["snapshot"]) {
                        assert_eq!(payload["snapshot"]["revision"], 1);
                        changed = true;
                    }
                }
                OutgoingFrame::Response {
                    id,
                    ok: true,
                    result: Some(snapshot),
                    ..
                } if id == 4 => {
                    assert!(contains_session(&snapshot));
                    assert_eq!(snapshot["revision"], 1);
                    saved = true;
                }
                OutgoingFrame::Event { .. } => continue,
                frame => panic!("Unexpected frame {frame:?}"),
            }
        }
        client.shutdown().await;

        let mut restarted = Client::start(&root.0, &settings).await;
        restarted.send(5, "get_workspace_snapshot", json!({})).await;
        loop {
            match restarted.read().await {
                OutgoingFrame::Response {
                    id,
                    ok: true,
                    result: Some(snapshot),
                    ..
                } if id == 5 => {
                    assert!(contains_session(&snapshot));
                    assert_eq!(snapshot["revision"], 0);
                    break;
                }
                OutgoingFrame::Event { .. } => continue,
                frame => panic!("Unexpected frame {frame:?}"),
            }
        }
        restarted.shutdown().await;
    })
    .await
    .expect("Daily protocol test timed out");
}

fn contains_session(snapshot: &Value) -> bool {
    snapshot["workspace"]["nodes"]
        .as_array()
        .is_some_and(|nodes| {
            nodes
                .iter()
                .any(|node| node["name"] == "Native session 原生会话")
        })
}

#[tokio::test]
async fn workspace_and_session_observations_have_independent_demand() {
    tokio::time::timeout(DEADLINE, async {
        let root = Workspace::new();
        let mut client = Client::start(&root.0, &root.0.join("settings")).await;
        let (workspace, _) = client
            .call(1, "observe_state", json!({"input":{"id":1}}))
            .await;
        assert!(workspace["activeSession"].is_null());
        let (first, _) = client
            .call(2, "observe_state", json!({"input":{"id":2,"sessionId":1}}))
            .await;
        assert_eq!(first["session"]["id"], 1);
        let (created, _) = client
            .call(
                3,
                "create_workspace_node",
                json!({"input":{
                    "parentId":workspace["workspace"]["rootId"],"kind":"session","name":"Second",
                }}),
            )
            .await;
        let second_id = created["workspace"]["activeSessionId"].as_u64().unwrap();
        let second_node = created["workspace"]["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["sessionId"] == second_id)
            .unwrap()["id"]
            .clone();
        let rename = |name| json!({"input":{"nodeId":second_node,"name":name}});
        let (_, events) = client
            .call(4, "rename_workspace_node", rename("Unobserved"))
            .await;
        assert!(events.iter().any(|(name, _)| name == "workspace://state"));
        assert!(events.iter().all(|(name, _)| name != "session://state"));

        let (second, _) = client
            .call(
                5,
                "observe_state",
                json!({"input":{"id":3,"sessionId":second_id}}),
            )
            .await;
        assert_eq!(second["session"]["title"], "Unobserved");
        let (_, events) = client
            .call(6, "rename_workspace_node", rename("Observed"))
            .await;
        let chat_events: Vec<_> = events
            .iter()
            .filter(|(name, _)| name == "session://state")
            .collect();
        assert_eq!(chat_events.len(), 1);
        assert_eq!(chat_events[0].1["sessionId"], second_id);
        assert_eq!(chat_events[0].1["kind"], "changed");

        client
            .call(7, "unobserve_state", json!({"input":{"id":3}}))
            .await;
        let (_, events) = client
            .call(8, "rename_workspace_node", rename("Released"))
            .await;
        assert!(events.iter().all(|(name, _)| name != "session://state"));
        let (first_again, _) = client
            .call(9, "get_session_snapshot", json!({"input":{"sessionId":1}}))
            .await;
        assert_eq!(first_again["session"], first["session"]);
        client.shutdown().await;
    })
    .await
    .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn terminal_can_be_reattached_after_the_workspace_process_is_replaced() {
    use base64::Engine as _;
    tokio::time::timeout(DEADLINE, async {
        let root = Workspace::new();
        let settings = root.0.join("settings");
        let mut workspace = Client::start(&root.0, &settings).await;
        let mut terminal =
            Client::start_with_args(&root.0, &settings, &["--terminal-worker"]).await;
        let (created, _) = terminal
            .call(1, "terminal_create", json!({"input":{"cwd":root.0}}))
            .await;
        let id = created["id"].clone();
        terminal
            .call(
                2,
                "terminal_observe",
                json!({"input":{"id":1,"terminalId":id}}),
            )
            .await;
        terminal
            .call(3, "terminal_unobserve", json!({"input":{"id":1}}))
            .await;
        workspace.process.kill().await.unwrap();
        let reopened = Client::start(&root.0, &settings).await;
        let (live, _) = terminal.call(4, "terminal_list", json!({})).await;
        assert_eq!(live[0]["id"], id);
        assert_eq!(live[0]["status"], "running");

        terminal
            .call(
                5,
                "terminal_write",
                json!({"input":{
                    "id":id,"data":"printf '%s%s\\n' DAILY_ PTY_REATTACHED\n"
                }}),
            )
            .await;
        let mut sequence = 10;
        loop {
            let (history, events) = terminal
                .call(sequence, "terminal_history", json!({"input":{"id":id}}))
                .await;
            assert!(events.iter().all(|(name, _)| name != "terminal://output"));
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(history["dataBase64"].as_str().unwrap())
                .unwrap();
            if String::from_utf8_lossy(&bytes).contains("DAILY_PTY_REATTACHED") {
                let (attached, _) = terminal
                    .call(
                        sequence + 1,
                        "terminal_observe",
                        json!({"input":{
                            "id":2,"terminalId":id,
                        }}),
                    )
                    .await;
                assert_eq!(attached["id"], id);
                assert!(
                    attached["endOffset"].as_u64().unwrap()
                        >= history["endOffset"].as_u64().unwrap()
                );
                break;
            }
            sequence += 2;
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        reopened.shutdown().await;
        terminal.shutdown().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn worktree_sessions_share_one_checkout_and_keep_the_primary_checkout_separate() {
    tokio::time::timeout(DEADLINE, async {
        let root = Workspace::new();
        let project = root.0.join("repository");
        std::fs::create_dir(&project).unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git").args(args).current_dir(&project).output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        };
        git(&["init"]);
        std::fs::create_dir(project.join("module")).unwrap();
        std::fs::write(project.join("module/file.txt"), "primary\n").unwrap();
        git(&["add", "module/file.txt"]);
        git(&["-c", "user.name=Daily", "-c", "user.email=daily@example.test", "commit", "-m", "Initial"]);
        let mut client = Client::start(&root.0, &root.0.join("settings")).await;
        let (added, _) = client.call(1, "add_project", json!({"input":{"path":project.join("module")}})).await;
        let project_id = added["workspace"]["projects"][0]["id"].clone();
        let input = json!({"input":{"projectId":project_id,"requestId":"test-checkout"}});
        let (created, _) = client.call(2, "create_worktree_session", input.clone()).await;
        let first = created["workspace"]["activeSessionId"].as_u64().unwrap();
        let checkout = &created["workspace"]["projects"][0]["checkouts"][0];
        let id = checkout["id"].clone();
        assert_eq!(checkout["relativeCwd"], "module");
        let path = root.0.join(".daily/worktrees").join(id.as_str().unwrap()).join("module");
        std::fs::write(path.join("file.txt"), "worktree\n").unwrap();
        let (primary_file, _) = client.call(3, "project_read_file", json!({"input":{
            "projectId":project_id,"path":"file.txt",
        }})).await;
        let (worktree_file, _) = client.call(4, "project_read_file", json!({"input":{
            "projectId":project_id,"checkoutId":id,"path":"file.txt",
        }})).await;
        assert_eq!(primary_file["content"], "primary\n");
        assert_eq!(worktree_file["content"], "worktree\n");
        let (second, _) = client.call(5, "create_workspace_node", json!({"input":{
            "parentId":created["workspace"]["rootId"],"kind":"session","name":"Second checkout chat",
            "projectId":project_id,"checkoutId":id,
        }})).await;
        let second_id = second["workspace"]["activeSessionId"].as_u64().unwrap();
        assert_ne!(second_id, first);
        let (replayed, _) = client.call(6, "create_worktree_session", input).await;
        assert_eq!(replayed["workspace"]["activeSessionId"], first);
        assert_eq!(replayed["workspace"]["projects"][0]["checkouts"].as_array().unwrap().len(), 1);
        client.shutdown().await;
        let mut reopened = Client::start(&root.0, &root.0.join("settings")).await;
        let (session, _) = reopened.call(1, "get_session_snapshot", json!({"input":{"sessionId":second_id}})).await;
        assert_eq!(session["session"]["checkoutId"], id);
        reopened.shutdown().await;
    }).await.unwrap();
}
