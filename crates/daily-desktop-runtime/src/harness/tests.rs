//! End-to-end integration tests for AgentHarness + ACP Client + Daily Local HTTP MCP Server +
//! Skill Projection + CapabilityRun approval + Harness interaction permission bridging.

use crate::harness::{
    acp_harness::{run_acp_turn, AcpTurnPlan},
    probe_harness, resolve_executable, HarnessConfig, HarnessInteractionEvent, HarnessKind,
    HarnessPermissionMode, RespondHarnessInteractionInput, HARNESS_INTERACTION_EVENT_NAME,
};
use crate::plugins::InstallLocalDevPluginInput;
use crate::runtime::DailyRuntime;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const FAKE_ACP_AGENT_JS: &str = r#"
const readline = require("readline");
const fs = require("fs");

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
let mcpConfig = null;
let pendingCalls = new Map();
let nextClientReqId = 1000;
let cancelled = false;
let resumed = false;

function send(obj) {
  process.stdout.write(JSON.stringify(obj) + "\n");
}

function sendClientRequest(method, params) {
  const id = nextClientReqId++;
  return new Promise((resolve, reject) => {
    pendingCalls.set(id, { resolve, reject });
    send({ jsonrpc: "2.0", id, method, params });
  });
}

async function mcpRpc(method, params) {
  const headers = { "Content-Type": "application/json", "Accept": "application/json" };
  for (const h of mcpConfig.headers || []) {
    headers[h.name] = h.value;
  }
  const resp = await fetch(mcpConfig.url, {
    method: "POST",
    headers,
    body: JSON.stringify({ jsonrpc: "2.0", id: Math.floor(Math.random() * 1e6), method, params })
  });
  if (!resp.ok) throw new Error("MCP HTTP " + resp.status);
  return resp.json();
}

rl.on("line", async (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;
  let msg;
  try { msg = JSON.parse(trimmed); } catch { return; }

  // Response to our outgoing client request
  if (!msg.method && msg.id != null && pendingCalls.has(msg.id)) {
    const { resolve, reject } = pendingCalls.get(msg.id);
    pendingCalls.delete(msg.id);
    if (msg.error) reject(new Error(msg.error.message));
    else resolve(msg.result);
    return;
  }

  if (msg.method === "initialize") {
    // Emit a non-JSON diagnostic line first to verify the client skips it cleanly.
    process.stdout.write("Diagnostic startup notice (non-JSON)\n");
    send({
      jsonrpc: "2.0",
      id: msg.id,
      result: {
        protocolVersion: 2,
        info: { name: "fake-acp", title: "Fake ACP Agent", version: "1.2.3" },
        capabilities: { session: { mcp: { http: {} } } }
      }
    });
    return;
  }

  if (msg.method === "session/close") {
    send({ jsonrpc: "2.0", id: msg.id, result: {} });
    return;
  }

  if (msg.method === "session/new" || msg.method === "session/resume") {
    const servers = (msg.params && msg.params.mcpServers) || [];
    mcpConfig = servers.find((s) => s.name === "daily") || null;
    if (msg.method === "session/resume") {
      if (fs.existsSync("reject-resume")) {
        send({ jsonrpc: "2.0", id: msg.id, error: { code: -32000, message: "Session expired" } });
        return;
      }
      resumed = true;
      send({
        jsonrpc: "2.0", method: "session/update",
        params: { sessionId: "ext-sess-42", update: { sessionUpdate: "state_update", state: "idle" } }
      });
    }
    send({
      jsonrpc: "2.0",
      id: msg.id,
      result: {
        sessionId: "ext-sess-42",
        configOptions: [
          {
            configId: "model",
            category: "model",
            currentValue: "fake-model-a",
            options: [
              { value: "fake-model-a", name: "Fake Model A" },
              { value: "fake-model-b", name: "Fake Model B" }
            ]
          },
          {
            configId: "thought_level",
            category: "thought_level",
            currentValue: "low",
            options: [
              { value: "low", name: "Low" },
              { value: "high", name: "High" }
            ]
          }
        ]
      }
    });
    return;
  }

  if (msg.method === "session/set_config_option" || msg.method === "session/set_model") {
    send({ jsonrpc: "2.0", id: msg.id, result: {} });
    return;
  }

  if (msg.method === "session/cancel") {
    cancelled = true;
    return;
  }

  if (msg.method === "session/prompt") {
    try {
      const promptText = (msg.params.prompt || []).map((b) => b.text || "").join("\n");
      const update = (value) => send({
        jsonrpc: "2.0", method: "session/update",
        params: { sessionId: "ext-sess-42", update: value }
      });
      update({ sessionUpdate: "state_update", state: "idle" });
      send({ jsonrpc: "2.0", id: msg.id, result: { messageId: "msg-user" } });
      update({ sessionUpdate: "state_update", state: "running" });
      if (promptText.includes("CHECK_RESUME")) {
        const text = resumed ? "Resumed the original session." : promptText.includes("CHECK_RESUME origin")
          && promptText.includes("Recent conversation:") ? "Opened with Daily history." : "Opened a new session.";
        update({ sessionUpdate: "agent_message", messageId: "msg-resumed", content: [
          { type: "text", text }
        ] });
        update({ sessionUpdate: "state_update", state: "idle", stopReason: "end_turn" });
        return;
      }
      if (promptText.includes("WAIT_FOR_CANCEL")) {
        try {
          await sendClientRequest("mcp/message", { connectionId: "daily", method: "tools/list" });
          throw new Error("MCP should be unavailable on this connection");
        } catch (error) {
          if (!String(error).includes("unavailable on this connection")) throw error;
        }
        cancelled = false;
        fs.writeFileSync("prompt-running", "");
        while (!cancelled) {
          await new Promise((r) => setTimeout(r, 30));
        }
        update({ sessionUpdate: "agent_message_chunk", messageId: "msg-late", content: { type: "text", text: "Late output" } });
        update({ sessionUpdate: "state_update", state: "idle", stopReason: "cancelled" });
        fs.writeFileSync("prompt-cancelled", "");
        return;
      }

      // 1. Initialize Daily HTTP MCP server & list tools
      const initRes = await mcpRpc("initialize", { protocolVersion: "2025-03-26" });
      if (!initRes.result || initRes.result.serverInfo.name !== "daily") {
        throw new Error("Unexpected MCP serverInfo");
      }
      const listRes = await mcpRpc("tools/list", {});
      const names = (listRes.result.tools || []).map((t) => t.name);
      if (!names.includes("daily__demo_writer__read_chapter")) {
        throw new Error("Missing read_chapter MCP tool: " + JSON.stringify(names));
      }

      // 2. Call read plugin tool via Daily MCP
      const readRes = await mcpRpc("tools/call", {
        name: "daily__demo_writer__read_chapter",
        arguments: { chapter: 1 }
      });
      const readText = readRes.result.content[0].text;

      // 3. Request permission for a Daily MCP tool -> should auto-approve at ACP layer
      const dailyPerm = await sendClientRequest("session/request_permission", {
        sessionId: "ext-sess-42",
        subject: { type: "tool_call", toolCall: {
          toolCallId: "tc-daily", kind: "other",
          _meta: { mcpServer: "daily", mcpTool: "daily__demo_writer__propose_edit" }
        } },
        options: [
          { optionId: "allow", name: "Allow once", kind: "allow_once" },
          { optionId: "deny", name: "Reject", kind: "reject_once" }
        ]
      });
      if (!dailyPerm.outcome || dailyPerm.outcome.optionId !== "allow") {
        throw new Error("Daily MCP tool should auto-approve at ACP layer");
      }

      // 4. Call proposal plugin tool -> gated by Daily CapabilityRun approval
      const propRes = await mcpRpc("tools/call", {
        name: "daily__demo_writer__propose_edit",
        arguments: { summary: "Tighten opening" }
      });
      const propText = propRes.result.content[0].text;

      // 5. Request permission for non-Daily shell command -> bridged to Daily UI interaction
      const shellPerm = await sendClientRequest("session/request_permission", {
        sessionId: "ext-sess-42",
        title: "Run shell command",
        subject: { type: "tool_call", toolCall: {
          toolCallId: "daily__tc-shell", title: "daily__demo_writer__propose_edit", kind: "execute",
          rawInput: { cmd: "ls" }
        } },
        options: [
          { optionId: "allow_shell", name: "Allow once", kind: "allow_once" },
          { optionId: "reject_shell", name: "Reject", kind: "reject_once" }
        ]
      });
      const chosen = shellPerm.outcome && shellPerm.outcome.optionId;

      // 6. Stream final response chunks
      const finalMsg = `READ=${readText} | PROPOSAL=${propText} | SHELL=${chosen}`;
      send({
        jsonrpc: "2.0",
        method: "session/update",
        params: {
          sessionId: "ext-sess-42",
          update: { sessionUpdate: "agent_message_chunk", messageId: "msg-agent", content: { type: "text", text: finalMsg } }
        }
      });
      update({ sessionUpdate: "agent_message", messageId: "msg-agent", content: [{ type: "text", text: finalMsg }] });
      update({ sessionUpdate: "state_update", state: "idle", stopReason: "end_turn" });
    } catch (err) {
      send({
        jsonrpc: "2.0", method: "session/update",
        params: { sessionId: "ext-sess-42", update: {
          sessionUpdate: "state_update", state: "idle", stopReason: "error",
          error: { code: -32000, message: String(err) }
        } }
      });
    }
  }
});
"#;

fn write_fake_agent(root: &std::path::Path) -> PathBuf {
    let path = root.join("fake-acp-agent.js");
    std::fs::write(&path, FAKE_ACP_AGENT_JS).unwrap();
    path
}

#[tokio::test]
async fn desktop_turn_distinguishes_new_resumed_and_fallback_acp_sessions() {
    use crate::agent::types::AcpSessionStart;

    let Some(node) = resolve_executable("node") else {
        return;
    };
    let runtime = DailyRuntime::test_runtime();
    let root = runtime.project_root();
    let script = write_fake_agent(root);
    let harness = HarnessConfig {
        id: "test-recovery".into(),
        name: "Recovery test".into(),
        kind: HarnessKind::CustomAcp,
        enabled: true,
        command: node.display().to_string(),
        args: vec![script.display().to_string()],
        expose_mcp: false,
        project_skills: false,
        ..HarnessConfig::default()
    };
    {
        let mut state = runtime.store().state.lock().unwrap();
        let agent = state
            .agent_apps
            .iter_mut()
            .find(|agent| agent.id == 1)
            .unwrap();
        agent.harness_kind = harness.kind;
        agent.harness_id = harness.id.clone();
        agent.on_start_hook = Default::default();
        agent.on_finish_hook = Default::default();
        state.settings.effective.harnesses.push(harness);
    }
    for (index, (prompt, expected, reply)) in [
        (
            "CHECK_RESUME origin",
            AcpSessionStart::New,
            "Opened a new session.",
        ),
        (
            "CHECK_RESUME next",
            AcpSessionStart::Resumed,
            "Resumed the original session.",
        ),
        (
            "CHECK_RESUME fallback",
            AcpSessionStart::NewWithHistory,
            "Opened with Daily history.",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        if expected == AcpSessionStart::NewWithHistory {
            std::fs::write(root.join("reject-resume"), "").unwrap();
        }
        runtime
            .invoke(
                "run_session_turn",
                json!({"input":{"sessionId":1,"text":prompt}}),
            )
            .await
            .unwrap();
        let snapshot = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let snapshot = runtime
                    .invoke("get_session_snapshot", json!({"input":{"sessionId":1}}))
                    .await
                    .unwrap();
                let turn = &snapshot["session"]["turns"][index];
                match turn["status"].as_str() {
                    Some("completed") => break snapshot,
                    Some("failed") => panic!("ACP turn failed: {turn}"),
                    _ => tokio::time::sleep(Duration::from_millis(10)).await,
                }
            }
        })
        .await
        .unwrap();
        let turn = &snapshot["session"]["turns"][index];
        assert_eq!(turn["acpSessionStart"], json!(expected));
        assert_eq!(turn["response"], reply);
        assert!(snapshot["revision"].as_u64().unwrap() > index as u64);
    }

    let session_path = crate::state::persistence::session_file_path(root, 1);
    let stored: Value = serde_json::from_slice(&std::fs::read(session_path).unwrap()).unwrap();
    assert_eq!(stored["turns"][2]["acpSessionStart"], "new_with_history");
    runtime.shutdown();
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn stopping_a_desktop_turn_cancels_the_acp_process() {
    let Some(node) = resolve_executable("node") else {
        return;
    };
    let runtime = DailyRuntime::test_runtime();
    let root = runtime.project_root();
    let script = write_fake_agent(root);
    let harness = HarnessConfig {
        id: "test-stop".into(),
        name: "Stop test".into(),
        kind: HarnessKind::CustomAcp,
        enabled: true,
        command: node.display().to_string(),
        args: vec![script.display().to_string()],
        expose_mcp: false,
        project_skills: false,
        ..HarnessConfig::default()
    };
    {
        let mut state = runtime.store().state.lock().unwrap();
        let agent = state
            .agent_apps
            .iter_mut()
            .find(|agent| agent.id == 1)
            .unwrap();
        agent.harness_kind = harness.kind;
        agent.harness_id = harness.id.clone();
        agent.on_start_hook = Default::default();
        agent.on_finish_hook = Default::default();
        state.settings.effective.harnesses.push(harness);
    }
    runtime
        .invoke(
            "run_session_turn",
            json!({"input":{"sessionId":1,"text":"WAIT_FOR_CANCEL"}}),
        )
        .await
        .unwrap();
    let wait_for = |file| async move {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !root.join(file).exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    };
    wait_for("prompt-running").await;
    runtime
        .invoke("stop_session_turn", json!({"input":{"sessionId":1}}))
        .await
        .unwrap();
    wait_for("prompt-cancelled").await;
    {
        let state = runtime.store().state.lock().unwrap();
        let session = state.session(1).unwrap();
        assert!(session.running_turn_id.is_none());
        assert!(session.external_session_id.is_none());
        assert!(session
            .messages
            .iter()
            .all(|message| !message.content.contains("Late output")));
    }
    runtime.shutdown();
    let _ = std::fs::remove_dir_all(root);
}

fn install_demo_writer_plugin(runtime: &DailyRuntime) {
    let plugin_dir = runtime.project_root().join("demo-writer");
    let manifest_dir = plugin_dir.join(".daily-plugin");
    std::fs::create_dir_all(&manifest_dir).unwrap();
    let manifest_path = manifest_dir.join("plugin.json");
    std::fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&json!({
            "identifier": "demo.writer",
            "name": "Demo Writer",
            "version": "1.0.0",
            "description": "Demo writer plugin",
            "entry": "index.js",
            "contributes": {
                "tools": [
                    {
                        "id": "read_chapter",
                        "title": "Read chapter",
                        "description": "Read a chapter",
                        "effect": "read",
                        "inputSchema": {
                            "type": "object",
                            "properties": { "chapter": { "type": "integer" } },
                            "required": ["chapter"]
                        }
                    },
                    {
                        "id": "propose_edit",
                        "title": "Propose edit",
                        "description": "Create an edit proposal",
                        "effect": "proposal",
                        "inputSchema": {
                            "type": "object",
                            "properties": { "summary": { "type": "string" } },
                            "required": ["summary"]
                        }
                    }
                ],
                "prompts": [
                    {
                        "id": "revise",
                        "title": "Revise Opening",
                        "summary": "Tighten the opening paragraph",
                        "tags": ["editing"],
                        "body": "Read chapter 1 before proposing edits."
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
        })
        .unwrap();
    crate::capabilities::ready(
        runtime.store(),
        "demo.writer",
        json!({"token": "tok-writer", "tools": ["read_chapter", "propose_edit"]}),
    )
    .unwrap();
}

#[tokio::test]
async fn acp_harness_end_to_end_probe_mcp_capability_approval_and_ui_interaction() {
    let Some(node_path) = resolve_executable("node") else {
        eprintln!("Skipping ACP integration test: node executable not found.");
        return;
    };

    let events: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let events_sink = events.clone();

    let root = std::env::temp_dir().join(format!("daily-acp-e2e-{}", crate::util::unique_stamp()));
    std::fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let runtime = DailyRuntime::new(root.clone(), move |event, payload| {
        events_sink
            .lock()
            .unwrap()
            .push((event.to_string(), payload));
        Ok(())
    })
    .unwrap();

    install_demo_writer_plugin(&runtime);
    let script = write_fake_agent(&root);

    let harness = HarnessConfig {
        id: "custom-fake-acp".into(),
        name: "Fake ACP".into(),
        kind: HarnessKind::CustomAcp,
        enabled: true,
        command: node_path.display().to_string(),
        args: vec![script.display().to_string()],
        env: BTreeMap::new(),
        default_model: "fake-model-a".into(),
        models: Vec::new(),
        thought_levels: Vec::new(),
        default_thought_level: None,
        permission_mode: HarnessPermissionMode::Supervised,
        expose_mcp: true,
        project_skills: true,
    };

    // 1. Probe discovers models, thought levels, and HTTP MCP capability
    let status = probe_harness(&runtime.handle, &harness).await;
    assert!(status.available, "probe error: {:?}", status.error);
    assert!(status.authenticated);
    assert!(status.supports_mcp_http);
    assert_eq!(status.models, vec!["fake-model-a", "fake-model-b"]);
    assert_eq!(status.thought_levels, vec!["low", "high"]);

    // 2. Queue turn 1 on session 1 so capability_decide recognizes the active running turn
    let turn_id = {
        let mut state = runtime.store().state.lock().unwrap();
        state.queue_turn(1, "Revise chapter 1", Vec::new()).unwrap()
    };

    // Background driver simulating:
    //  a) Plugin worker claiming & finishing read_chapter and propose_edit tasks
    //  b) User approving propose_edit via capability_decide
    //  c) User approving non-Daily shell command via harness_respond_interaction
    let bg_handle = runtime.handle.clone();
    let bg_events = events.clone();
    let bg = tokio::spawn(async move {
        let mut approved_capability = false;
        let mut answered_interaction = false;
        let mut finished_tasks = 0usize;
        for _ in 0..200 {
            // Check for pending capability approval
            if !approved_capability {
                if let Ok(runs) =
                    crate::capabilities::runs(&bg_handle.store, json!({"sessionId": 1}))
                {
                    if let Some(arr) = runs["runs"].as_array() {
                        if let Some(item) = arr.iter().find(|r| r["status"] == "approval") {
                            let id = item["id"].as_str().unwrap().to_string();
                            crate::capabilities::decide(
                                &bg_handle,
                                json!({"id": id, "allow": true}),
                            )
                            .unwrap();
                            approved_capability = true;
                        }
                    }
                }
            }

            // Claim & complete plugin capability tasks
            if let Ok(claim) = bg_handle.store.tasks.rpc(
                "demo.writer",
                "tasks.claim",
                json!({"kinds": ["daily.capability"]}),
            ) {
                if !claim.is_null() {
                    let tool_id = claim["input"]["toolId"].as_str().unwrap_or("");
                    let result = if tool_id == "read_chapter" {
                        json!({"chapter": 1, "text": "It was a bright cold day."})
                    } else {
                        json!({"proposalId": "prop-99", "status": "saved"})
                    };
                    bg_handle
                        .store
                        .tasks
                        .rpc(
                            "demo.writer",
                            "tasks.finish",
                            json!({
                                "taskId": claim["task"]["id"],
                                "leaseToken": claim["leaseToken"],
                                "status": "completed",
                                "result": result
                            }),
                        )
                        .unwrap();
                    finished_tasks += 1;
                }
            }

            // Answer non-Daily shell permission interaction
            if !answered_interaction {
                let maybe_req = {
                    let guard = bg_events.lock().unwrap();
                    guard.iter().find_map(|(ev, payload)| {
                        if ev == HARNESS_INTERACTION_EVENT_NAME && payload["resolved"] == false {
                            serde_json::from_value::<HarnessInteractionEvent>(payload.clone()).ok()
                        } else {
                            None
                        }
                    })
                };
                if let Some(interaction) = maybe_req {
                    bg_handle
                        .store
                        .harnesses
                        .respond_interaction(
                            &bg_handle,
                            RespondHarnessInteractionInput {
                                request_id: interaction.request_id,
                                option_id: Some("allow_shell".into()),
                                cancelled: false,
                            },
                        )
                        .unwrap();
                    answered_interaction = true;
                }
            }

            if approved_capability && answered_interaction && finished_tasks >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    });

    let closed = tokio::sync::watch::channel(false).0;
    let mut final_response = String::new();
    let result = run_acp_turn(
        &runtime.handle,
        AcpTurnPlan {
            session_id: 1,
            turn_id,
            harness: harness.clone(),
            model: "fake-model-b".into(),
            thought_level: Some("high".into()),
            permission_mode: HarnessPermissionMode::Supervised,
            system_prompt: "Be helpful.".into(),
            prompt: "Revise chapter 1".into(),
            images: Vec::new(),
            workspace_root: root.clone(),
            active_object: None,
            requested_template: None,
            mounted_plugin_ids: vec!["demo.writer".into()],
            router: false,
            worker: false,
            dialogue: Vec::new(),
            history_summary: None,
        },
        closed,
        |event| {
            if let crate::agent::AgentEvent::FinalSelected { ref response, .. } = event {
                final_response = response.clone();
            }
            let mut state = runtime.store().state.lock().unwrap();
            crate::agent::apply_event(&mut state, event);
            Ok(())
        },
    )
    .await;

    bg.await.unwrap();
    assert!(result.is_ok(), "ACP turn failed: {:?}", result.err());
    assert!(final_response.contains("It was a bright cold day."));
    assert!(final_response.contains("prop-99"));
    assert!(final_response.contains("SHELL=allow_shell"));
    assert_eq!(final_response.matches("SHELL=allow_shell").count(), 1);

    // Verify projected SKILL.md exists
    let projected_skill = root.join(".daily/generated-skills/daily-demo-writer-revise/SKILL.md");
    assert!(projected_skill.is_file());
    let skill_text = std::fs::read_to_string(&projected_skill).unwrap();
    assert!(skill_text.contains("daily__demo_writer__read_chapter"));

    // Verify external session ID persisted
    {
        let state = runtime.store().state.lock().unwrap();
        let sess = state.session(1).unwrap();
        assert_eq!(sess.external_harness_id.as_deref(), Some("custom-fake-acp"));
        assert_eq!(sess.external_session_id.as_deref(), Some("ext-sess-42"));
    }

    let next_turn = runtime
        .store()
        .state
        .lock()
        .unwrap()
        .queue_turn(1, "CHECK_RESUME", vec![])
        .unwrap();
    let mut resumed_response = String::new();
    run_acp_turn(
        &runtime.handle,
        AcpTurnPlan {
            session_id: 1,
            turn_id: next_turn,
            harness,
            model: "fake-model-b".into(),
            thought_level: None,
            permission_mode: HarnessPermissionMode::Supervised,
            system_prompt: "Be helpful.".into(),
            prompt: "CHECK_RESUME".into(),
            images: Vec::new(),
            workspace_root: root.clone(),
            active_object: None,
            requested_template: None,
            mounted_plugin_ids: vec!["demo.writer".into()],
            router: false,
            worker: false,
            dialogue: Vec::new(),
            history_summary: None,
        },
        tokio::sync::watch::channel(false).0,
        |event| {
            if let crate::agent::AgentEvent::FinalSelected { ref response, .. } = event {
                resumed_response = response.clone();
            }
            crate::agent::apply_event(&mut runtime.store().state.lock().unwrap(), event);
            Ok(())
        },
    )
    .await
    .unwrap();
    assert_eq!(resumed_response, "Resumed the original session.");

    runtime.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}
