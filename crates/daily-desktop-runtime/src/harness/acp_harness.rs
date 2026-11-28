//! External ACP Agent Harness driver (`AntigravityAcp`, `ClaudeAcp`, `CodexAcp`, `CustomAcp`).
//!
//! Handles turn-scoped connections to new or resumed ACP sessions, MCP server injection
//! (`acp`, `http`, or `--mcp-stdio`), Skill projection, and streaming `session/update` events
//! into Daily's `AgentEvent` / `TurnDelta`. Probing, permissions, prompt assembly, and
//! harness-specific quirks live in sibling submodules.

use super::permissions::{cancelled_permission, handle_permission_request};
use super::prompt::{
    build_acp_prompt_text, extract_content_text, extract_prompt_result_text,
    extract_tool_update_content, previous_dialogue, resolve_thought_level_for_server,
};
use super::quirks::{
    classify_init_error, is_failed_precondition_output, missing_binary_hint, pick_auth_method,
    preferred_protocol_version, session_args,
};
use crate::agent::types::{AcpSessionStart, ChatHistorySummary, DialogueMessage};
use crate::agent::{AgentEvent, DriveTurnResult, TurnCheckpoint};
use crate::capabilities::ObjectRef;
use crate::harness::acp_client::{
    parse_session_models, AcpClient, AcpIncomingRequest, AcpNotification,
};
use crate::harness::{resolve_executable, HarnessConfig, HarnessKind, HarnessPermissionMode};
use crate::mcp::{McpRegistration, McpTurnScope};
use crate::model::{ModelInlineImage, ModelProviderKind};
use crate::runtime::context::RuntimeContext;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::{mpsc, watch};

const INIT_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const AUTH_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const SESSION_TIMEOUT: Duration = Duration::from_secs(20);
const CONFIG_TIMEOUT: Duration = Duration::from_secs(15);
const CANCEL_TIMEOUT: Duration = Duration::from_secs(2);
const PROMPT_TIMEOUT: Duration = Duration::from_secs(60 * 30);

pub(crate) struct AcpTurnPlan {
    pub(crate) session_id: u64,
    pub(crate) turn_id: u64,
    pub(crate) harness: HarnessConfig,
    pub(crate) model: String,
    pub(crate) thought_level: Option<String>,
    pub(crate) permission_mode: HarnessPermissionMode,
    pub(crate) system_prompt: String,
    pub(crate) prompt: String,
    pub(crate) images: Vec<ModelInlineImage>,
    pub(crate) workspace_root: PathBuf,
    pub(crate) active_object: Option<ObjectRef>,
    pub(crate) requested_template: Option<Value>,
    pub(crate) mounted_plugin_ids: Vec<String>,
    pub(crate) router: bool,
    pub(crate) worker: bool,
    pub(crate) dialogue: Vec<DialogueMessage>,
    pub(crate) history_summary: Option<ChatHistorySummary>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AcpProtocol {
    V1,
    V2,
}

impl AcpProtocol {
    pub(super) fn mcp_capability(self, result: &Value, name: &str) -> bool {
        let transport = match self {
            Self::V1 => &result["agentCapabilities"]["mcpCapabilities"][name],
            Self::V2 => &result["capabilities"]["session"]["mcp"][name],
        };
        match self {
            Self::V1 => transport == true,
            Self::V2 => transport.is_object(),
        }
    }

    pub(super) fn auth_method(self) -> &'static str {
        match self {
            Self::V1 => "authenticate",
            Self::V2 => "auth/login",
        }
    }
}

pub(super) struct AcpMcpBridge {
    pub(super) registration: Option<McpRegistration>,
    via_acp: bool,
    connections: HashSet<String>,
}

struct AcpSession {
    acp_session_id: String,
    client: AcpClient,
    protocol: AcpProtocol,
    incoming_rx: mpsc::UnboundedReceiver<AcpIncomingRequest>,
    notif_rx: mpsc::UnboundedReceiver<AcpNotification>,
    bridge: AcpMcpBridge,
    supports_close: bool,
    model_config_id: Option<String>,
    thought_config_id: Option<String>,
    available_thought_levels: Vec<String>,
    current_model: Option<String>,
    current_thought_level: Option<String>,
}

impl Drop for AcpSession {
    fn drop(&mut self) {
        self.client.shutdown();
    }
}

/// Attach an ACP connection to one Daily turn. A resumed Agent session gets a fresh MCP
/// registration so late requests from the previous connection cannot enter the next turn.
pub(crate) async fn run_acp_turn<F>(
    app: &RuntimeContext,
    plan: AcpTurnPlan,
    closed: watch::Sender<bool>,
    mut emit_event: F,
) -> Result<DriveTurnResult, String>
where
    F: FnMut(AgentEvent) -> Result<(), String>,
{
    let mut stop = closed.subscribe();
    if *stop.borrow() {
        return Ok(DriveTurnResult::Completed);
    }
    emit_event(AgentEvent::TurnStarted {
        session_id: plan.session_id,
        turn_id: plan.turn_id,
    })?;
    let skills = if plan.harness.project_skills && !plan.router && !plan.worker {
        Some(crate::skills::sync_projected_skills(
            &app.store,
            Some(&plan.mounted_plugin_ids),
        )?)
    } else {
        None
    };
    let (mut session, session_start) = tokio::select! {
        biased;
        _ = stop.wait_for(|value| *value) => return Ok(DriveTurnResult::Completed),
        setup = open_acp_session(app, &plan, closed.clone()) => setup?,
    };
    let result = run_acp_prompt(
        app,
        &plan,
        &mut session,
        &closed,
        skills.as_ref(),
        &mut emit_event,
        session_start,
    )
    .await;
    if result.is_err() && *closed.borrow() {
        let _ = session.client.notify(
            "session/cancel",
            json!({"sessionId": session.acp_session_id}),
        );
    }
    closed.send_replace(true);
    app.store
        .harnesses
        .cancel_turn_interactions(app, plan.session_id, plan.turn_id);
    if session.supports_close {
        let _ = session
            .client
            .request(
                "session/close",
                json!({"sessionId": session.acp_session_id}),
                CANCEL_TIMEOUT,
            )
            .await;
    }
    session.client.finish(CANCEL_TIMEOUT).await;
    result
}

async fn run_acp_prompt<F>(
    app: &RuntimeContext,
    plan: &AcpTurnPlan,
    active: &mut AcpSession,
    closed: &watch::Sender<bool>,
    skills_bundle: Option<&crate::skills::ProjectedSkillsBundle>,
    emit_event: &mut F,
    session_start: AcpSessionStart,
) -> Result<DriveTurnResult, String>
where
    F: FnMut(AgentEvent) -> Result<(), String>,
{
    let mut stop = closed.subscribe();
    tokio::select! {
        biased;
        _ = stop.wait_for(|value| *value) => return Ok(DriveTurnResult::Completed),
        configured = async {
            emit_event(AgentEvent::AcpSessionOpened {
                session_id: plan.session_id,
                turn_id: plan.turn_id,
                start: session_start,
            })?;
            apply_requested_configuration(active, plan).await
        } => configured?,
    }
    let display_model = active
        .current_model
        .as_deref()
        .unwrap_or(&plan.harness.name);
    emit_event(AgentEvent::ModelRequestStarted {
        checkpoint: None,
        session_id: plan.session_id,
        turn_id: plan.turn_id,
        ply: 1,
        provider_kind: ModelProviderKind::OpenAiCompatible,
        model: format!("{} / {}", plan.harness.name, display_model),
    })?;

    // Session setup (including v1 load replay) preceded this prompt.
    while active.notif_rx.try_recv().is_ok() {}
    let prompt_text = build_acp_prompt_text(
        plan,
        session_start != AcpSessionStart::Resumed,
        skills_bundle,
    );
    let mut prompt_blocks = vec![json!({"type": "text", "text": prompt_text})];
    for image in &plan.images {
        prompt_blocks.push(json!({
            "type": "image",
            "data": image.data_base64,
            "mimeType": image.mime_type,
        }));
    }

    if let Some(registration) = &active.bridge.registration {
        registration.scope.start_prompt();
    }
    let client = active.client.clone();
    let prompt = client.request(
        "session/prompt",
        json!({"sessionId": active.acp_session_id, "prompt": prompt_blocks}),
        PROMPT_TIMEOUT + CANCEL_TIMEOUT,
    );
    tokio::pin!(prompt);
    let deadline = tokio::time::sleep(PROMPT_TIMEOUT);
    tokio::pin!(deadline);
    let mut updates = PromptUpdates::default();
    let mut accepted = false;
    let mut cancelling = false;
    let mut timed_out = false;
    let mut ignore_event = |_| Ok(());
    let mut deferred = active
        .bridge
        .registration
        .as_ref()
        .map(|item| item.scope.deferred.subscribe());
    let deferred_call = async {
        if let Some(receiver) = deferred.as_mut() {
            if let Ok(value) = receiver.wait_for(Option::is_some).await {
                return value.clone().expect("The deferred call was present");
            }
        }
        std::future::pending::<crate::mcp::DeferredCall>().await
    };
    tokio::pin!(deferred_call);
    let outcome = loop {
        tokio::select! {
            biased;
            _ = stop.wait_for(|value| *value), if !cancelling => {
                cancelling = true;
                let _ = client.notify("session/cancel", json!({"sessionId": active.acp_session_id}));
                deadline.as_mut().reset(tokio::time::Instant::now() + CANCEL_TIMEOUT);
            }
            call = &mut deferred_call, if !cancelling => {
                let _ = client.notify("session/cancel", json!({"sessionId": active.acp_session_id}));
                emit_event(AgentEvent::AsyncToolPending {
                    session_id: plan.session_id,
                    turn_id: plan.turn_id,
                    ply: updates.next_ply,
                    tool_id: call.tool_id,
                    tool_name: call.title,
                    rationale: "Waiting for a plugin tool decision.".into(),
                    input: call.input,
                    pending_message: call.message,
                    metadata: json!({"capabilityCall":call.id}),
                    observations: Vec::new(),
                    call: None,
                })?;
                return Ok(DriveTurnResult::Paused);
            }
            _ = &mut deadline => {
                if cancelling {
                    break Value::Null;
                }
                timed_out = true;
                cancelling = true;
                closed.send_replace(true);
                app.store.harnesses.cancel_turn_interactions(app, plan.session_id, plan.turn_id);
                let _ = client.notify("session/cancel", json!({"sessionId": active.acp_session_id}));
                deadline.as_mut().reset(tokio::time::Instant::now() + CANCEL_TIMEOUT);
            }
            response = &mut prompt, if !accepted => {
                let response = match response {
                    Ok(response) => response,
                    Err(_) if cancelling => break Value::Null,
                    Err(error) => return Err(error),
                };
                if active.protocol == AcpProtocol::V1 {
                    while let Ok(notification) = active.notif_rx.try_recv() {
                        if !cancelling {
                            updates.handle(plan, &active.acp_session_id, active.protocol, &notification, emit_event)?;
                        }
                    }
                    break response;
                }
                if !response["messageId"].is_string() {
                    return Err("ACP v2 did not acknowledge the user message.".into());
                }
                accepted = true;
            }
            notification = active.notif_rx.recv() => {
                let Some(notification) = notification else {
                    if cancelling {
                        break Value::Null;
                    }
                    return Err("ACP process closed before the turn finished.".into());
                };
                if cancelling {
                    updates.handle(plan, &active.acp_session_id, active.protocol, &notification, &mut ignore_event)?;
                } else {
                    updates.handle(plan, &active.acp_session_id, active.protocol, &notification, emit_event)?;
                }
            }
            Some(request) = active.incoming_rx.recv() => {
                if request.method == "session/request_permission" {
                    if cancelling || *closed.borrow() || request.params["sessionId"] != active.acp_session_id {
                        let _ = client.send_response(request.id, cancelled_permission());
                    } else {
                        handle_permission_request(app, plan, &client, &active.bridge, request);
                    }
                } else {
                    active.bridge.handle_request(app, &client, request);
                }
            }
        }
        if accepted {
            if let Some(outcome) = updates.outcome.take() {
                break outcome;
            }
        }
    };

    if timed_out {
        return Err("ACP turn timed out.".into());
    }
    if *closed.borrow() {
        return Ok(DriveTurnResult::Completed);
    }
    closed.send_replace(true);
    let reason = outcome["stopReason"].as_str().unwrap_or_default();
    if matches!(reason, "error" | "cancelled") {
        return Err(outcome["error"]["message"]
            .as_str()
            .unwrap_or(if reason == "cancelled" {
                "ACP turn was cancelled."
            } else {
                "ACP turn failed."
            })
            .to_string());
    }

    let final_text = updates
        .messages
        .into_iter()
        .map(|(_, text)| text)
        .collect::<Vec<_>>()
        .join("\n\n");
    let final_text = if final_text.trim().is_empty() {
        extract_prompt_result_text(&outcome)
            .unwrap_or_else(|| "Completed without text output.".into())
    } else {
        final_text
    };
    if is_failed_precondition_output(plan.harness.kind, &final_text) {
        return Err(final_text.trim().to_owned());
    }
    if outcome["background"].as_array().is_none_or(Vec::is_empty) {
        save_external_session(app, plan, &active.acp_session_id)?;
    }
    emit_event(AgentEvent::FinalSelected {
        session_id: plan.session_id,
        turn_id: plan.turn_id,
        ply: updates.next_ply,
        rationale: format!("Completed via {}.", plan.harness.name),
        raw_output: final_text.clone(),
        response: final_text,
        truncated: reason == "max_tokens",
    })?;
    emit_event(AgentEvent::TurnCompleted {
        session_id: plan.session_id,
        turn_id: plan.turn_id,
        strategy: format!("Completed via {}.", plan.harness.name),
    })?;
    Ok(DriveTurnResult::Completed)
}

async fn apply_requested_configuration(
    active: &mut AcpSession,
    plan: &AcpTurnPlan,
) -> Result<(), String> {
    let requested_model = if !plan.model.trim().is_empty() {
        plan.model.trim().to_string()
    } else {
        plan.harness.default_model.clone()
    };
    if !requested_model.is_empty()
        && active.current_model.as_deref() != Some(requested_model.as_str())
    {
        let applied = if let Some(config_id) = active.model_config_id.clone() {
            active
                .client
                .request(
                    "session/set_config_option",
                    json!({
                        "sessionId": active.acp_session_id,
                        "configId": config_id,
                        "value": requested_model
                    }),
                    CONFIG_TIMEOUT,
                )
                .await
        } else {
            active
                .client
                .request(
                    "session/set_model",
                    json!({
                        "sessionId": active.acp_session_id,
                        "modelId": requested_model
                    }),
                    CONFIG_TIMEOUT,
                )
                .await
        };
        match applied {
            Ok(value) => {
                let catalog = parse_session_models(&value);
                if let Some(model) = catalog
                    .default_model
                    .filter(|model| model != &requested_model)
                {
                    return Err(format!(
                        "ACP kept model '{model}' after requesting '{requested_model}'."
                    ));
                }
                active.current_model = Some(requested_model.clone());
            }
            Err(error) => {
                return Err(format!(
                    "ACP could not select model '{requested_model}': {error}"
                ))
            }
        }
    }

    let requested_thought = plan
        .thought_level
        .clone()
        .or_else(|| plan.harness.default_thought_level.clone())
        .map(|level| resolve_thought_level_for_server(&level, &active.available_thought_levels));
    if let (Some(level), Some(config_id)) = (requested_thought, active.thought_config_id.clone()) {
        if active.current_thought_level.as_deref() != Some(level.as_str()) {
            let applied = active
                .client
                .request(
                    "session/set_config_option",
                    json!({
                        "sessionId": active.acp_session_id,
                        "configId": config_id,
                        "value": level
                    }),
                    CONFIG_TIMEOUT,
                )
                .await;
            if applied.is_ok() {
                active.current_thought_level = Some(level);
            }
        }
    }
    Ok(())
}

async fn open_acp_session(
    app: &RuntimeContext,
    plan: &AcpTurnPlan,
    closed: watch::Sender<bool>,
) -> Result<(AcpSession, AcpSessionStart), String> {
    let binary = resolve_executable(&plan.harness.command)
        .ok_or_else(|| missing_binary_hint(&plan.harness))?;
    let args = session_args(&plan.harness, plan.router || plan.worker);
    let (client, mut incoming_rx, mut notif_rx) =
        AcpClient::spawn(&binary, &args, &plan.workspace_root, &plan.harness.env)?;
    let (protocol, init_result) =
        initialize(&client, plan.harness.kind)
            .await
            .map_err(|error| {
                classify_init_error(plan.harness.kind, &error, &client.diagnostics_summary())
            })?;
    if let Some(method_id) = pick_auth_method(protocol, plan.harness.kind, &init_result) {
        client
            .request(
                protocol.auth_method(),
                json!({"methodId": method_id}),
                AUTH_TIMEOUT,
            )
            .await
            .map_err(|error| match client.extract_auth_url() {
                Some(url) => format!("{error}. Authenticate at: {url}"),
                None => error,
            })?;
    }

    let mut bridge = AcpMcpBridge {
        registration: None,
        via_acp: false,
        connections: HashSet::new(),
    };
    let mut mcp_servers = Vec::new();
    if plan.worker && !plan.harness.expose_mcp {
        return Err("Daily MCP must be enabled for this ACP role.".into());
    }
    if plan.harness.expose_mcp {
        let mut scope = McpTurnScope::new(
            plan.session_id,
            plan.turn_id,
            plan.mounted_plugin_ids
                .iter()
                .map(|id| crate::plugins::canonical_plugin_id(id))
                .collect(),
            plan.active_object.clone(),
            plan.workspace_root.clone(),
            plan.worker
                || matches!(
                    plan.permission_mode,
                    HarnessPermissionMode::Supervised | HarnessPermissionMode::AutoAcceptEdits
                ),
            closed,
        );
        scope.router = plan.router;
        scope.worker = plan.worker;
        let registration = app.store.mcp.register_turn(scope)?;
        if protocol.mcp_capability(&init_result, "http") {
            let url = app.store.mcp.ensure_started(app).await?;
            mcp_servers.push(json!({
                "type": "http",
                "name": "daily",
                "url": url,
                "headers": [{"name": "Authorization", "value": format!("Bearer {}", registration.token)}],
            }));
        } else if protocol.mcp_capability(&init_result, "acp") {
            bridge.via_acp = true;
            mcp_servers.push(json!({"type": "acp", "serverId": "daily", "name": "daily"}));
        } else if protocol == AcpProtocol::V1 || protocol.mcp_capability(&init_result, "stdio") {
            let url = app.store.mcp.ensure_started(app).await?;
            let exe = std::env::current_exe()
                .map_err(|error| format!("Failed to locate Daily MCP bridge binary: {error}"))?;
            let mut server = json!({
                "name": "daily",
                "command": exe,
                "args": ["--mcp-stdio", url],
                "env": [{"name": "DAILY_MCP_TOKEN", "value": registration.token}],
            });
            if protocol == AcpProtocol::V2 {
                server["type"] = json!("stdio");
            }
            mcp_servers.push(server);
        } else {
            return Err("This ACP Agent does not advertise a Daily MCP transport.".into());
        }
        bridge.registration = Some(registration);
    }
    if plan.router || plan.worker {
        let version = match protocol {
            AcpProtocol::V1 => 1,
            AcpProtocol::V2 => 2,
        };
        let transport = mcp_servers.first().map_or("disabled", |server| {
            server["type"].as_str().unwrap_or("stdio")
        });
        let _ = app.emit(
            daily_app_protocol::events::EVENT_HARNESS_RUN,
            json!({
                "sessionId":plan.session_id, "turnId":plan.turn_id, "harnessId":plan.harness.id,
                "role":if plan.router { "router" } else { "worker" }, "protocol":version, "mcpTransport":transport,
            }),
        );
    }

    // An interrupted external run must never be resumed with the next Daily turn's credentials.
    let prior = {
        let mut state = app.store.state.lock().map_err(|error| error.to_string())?;
        let session = state
            .session_mut(plan.session_id)
            .filter(|session| session.running_turn_id == Some(plan.turn_id))
            .ok_or("This ACP turn has ended.")?;
        let prior = session.external_session_id.take();
        let matches =
            session.external_harness_id.take().as_deref() == Some(plan.harness.id.as_str());
        if prior.is_some() {
            state.persist_session(&app.store.project_root, plan.session_id)?;
        }
        prior.filter(|_| matches)
    };
    let restore_method = match protocol {
        AcpProtocol::V2 if init_result["capabilities"]["session"].is_object() => {
            Some("session/resume")
        }
        AcpProtocol::V1
            if init_result["agentCapabilities"]["sessionCapabilities"]["resume"].is_object() =>
        {
            Some("session/resume")
        }
        AcpProtocol::V1 if init_result["agentCapabilities"]["loadSession"] == true => {
            Some("session/load")
        }
        _ => None,
    };
    let mut attached = None;
    if let (Some(id), Some(method)) = (prior, restore_method) {
        let res = session_setup_request(
            app,
            &client,
            &mut bridge,
            &mut incoming_rx,
            method,
            json!({
                "sessionId": id, "cwd": plan.workspace_root, "mcpServers": mcp_servers
            }),
        )
        .await;
        if let Ok(mut res) = res {
            let object = res.as_object_mut().ok_or("Invalid ACP resume response.")?;
            let session_id = object.entry("sessionId").or_insert_with(|| json!(id));
            if session_id.as_str() != Some(id.as_str()) {
                return Err(
                    "ACP reported a different session ID while restoring the previous session."
                        .into(),
                );
            }
            let mut resumable = protocol == AcpProtocol::V1;
            while let Ok(notification) = notif_rx.try_recv() {
                if let Some(update) = session_update(&notification, &id) {
                    if update["sessionUpdate"] == "state_update" {
                        resumable = update["state"] == "idle"
                            && update["background"].as_array().is_none_or(Vec::is_empty);
                    }
                }
            }
            if !resumable {
                return Err("The previous ACP session could not be safely resumed. Send a new message to start a fresh session.".into());
            }
            attached = Some(res);
        }
    }
    let session_start = if attached.is_some() {
        AcpSessionStart::Resumed
    } else if plan.history_summary.is_some() || previous_dialogue(plan).next().is_some() {
        AcpSessionStart::NewWithHistory
    } else {
        AcpSessionStart::New
    };
    let res = match attached {
        Some(res) => res,
        None => {
            session_setup_request(
                app,
                &client,
                &mut bridge,
                &mut incoming_rx,
                "session/new",
                json!({
                    "cwd": plan.workspace_root, "mcpServers": mcp_servers
                }),
            )
            .await?
        }
    };
    let acp_session_id = res["sessionId"]
        .as_str()
        .filter(|id| !id.trim().is_empty())
        .ok_or("ACP session response did not include a sessionId.")?
        .to_string();
    let catalog = parse_session_models(&res);
    Ok((
        AcpSession {
            acp_session_id,
            client,
            protocol,
            incoming_rx,
            notif_rx,
            bridge,
            supports_close: protocol == AcpProtocol::V2
                || init_result["agentCapabilities"]["sessionCapabilities"]["close"].is_object(),
            model_config_id: catalog.model_config_id,
            thought_config_id: catalog.thought_config_id,
            available_thought_levels: catalog.thought_levels,
            current_model: catalog.default_model,
            current_thought_level: catalog.default_thought_level,
        },
        session_start,
    ))
}

async fn session_setup_request(
    app: &RuntimeContext,
    client: &AcpClient,
    bridge: &mut AcpMcpBridge,
    incoming: &mut mpsc::UnboundedReceiver<AcpIncomingRequest>,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let response = client.request(method, params, SESSION_TIMEOUT);
    tokio::pin!(response);
    loop {
        tokio::select! {
            result = &mut response => return result,
            Some(request) = incoming.recv() => bridge.handle_request(app, client, request),
        }
    }
}

fn save_external_session(app: &RuntimeContext, plan: &AcpTurnPlan, id: &str) -> Result<(), String> {
    let mut state = app.store.state.lock().map_err(|error| error.to_string())?;
    let session = state
        .session_mut(plan.session_id)
        .ok_or("Session was not found.")?;
    if session.running_turn_id == Some(plan.turn_id) {
        session.external_harness_id = Some(plan.harness.id.clone());
        session.external_session_id = Some(id.to_owned());
        state.persist_session(&app.store.project_root, plan.session_id)?;
    }
    Ok(())
}

fn session_update<'a>(notification: &'a AcpNotification, session_id: &str) -> Option<&'a Value> {
    (notification.method == "session/update" && notification.params["sessionId"] == session_id)
        .then(|| &notification.params["update"])
}

struct PromptUpdates {
    messages: Vec<(String, String)>,
    tools: HashMap<String, (usize, String)>,
    next_ply: usize,
    started: bool,
    outcome: Option<Value>,
}

impl Default for PromptUpdates {
    fn default() -> Self {
        Self {
            messages: Vec::new(),
            tools: HashMap::new(),
            next_ply: 1,
            started: false,
            outcome: None,
        }
    }
}

impl PromptUpdates {
    fn handle(
        &mut self,
        plan: &AcpTurnPlan,
        session_id: &str,
        protocol: AcpProtocol,
        notification: &AcpNotification,
        emit: &mut impl FnMut(AgentEvent) -> Result<(), String>,
    ) -> Result<(), String> {
        let Some(update) = session_update(notification, session_id) else {
            return Ok(());
        };
        let kind = update["sessionUpdate"].as_str().unwrap_or_default();
        match kind {
            "state_update" if protocol == AcpProtocol::V2 => match update["state"].as_str() {
                Some("running" | "requires_action") => self.started = true,
                Some("idle") if self.started && self.outcome.is_none() => {
                    self.outcome = Some(update.clone())
                }
                _ => {}
            },
            "agent_message_chunk" | "agent_message" => {
                let message_id = update["messageId"].as_str().unwrap_or_default();
                let index = match self.messages.iter().position(|(id, _)| id == message_id) {
                    Some(index) => index,
                    None => {
                        self.messages.push((message_id.to_owned(), String::new()));
                        self.messages.len() - 1
                    }
                };
                let text = &mut self.messages[index].1;
                let chunk = if kind == "agent_message" {
                    let Some(content) = update.get("content") else {
                        return Ok(());
                    };
                    let updated = extract_content_text(Some(content)).unwrap_or_default();
                    let new_chunk = updated
                        .strip_prefix(text.as_str())
                        .unwrap_or_default()
                        .to_owned();
                    *text = updated;
                    new_chunk
                } else {
                    let chunk = extract_content_text(update.get("content")).unwrap_or_default();
                    text.push_str(&chunk);
                    chunk
                };
                if !chunk.is_empty() {
                    emit(AgentEvent::ModelStreamChunk {
                        session_id: plan.session_id,
                        turn_id: plan.turn_id,
                        ply: self.next_ply,
                        text: chunk,
                    })?;
                }
            }
            "tool_call" | "tool_call_update" => {
                let Some(id) = update["toolCallId"].as_str() else {
                    return Ok(());
                };
                let status = update["status"].as_str().unwrap_or_default();
                if (kind == "tool_call" || protocol == AcpProtocol::V2)
                    && !self.tools.contains_key(id)
                {
                    let title = update["title"].as_str().unwrap_or(id).to_owned();
                    self.tools
                        .insert(id.to_string(), (self.next_ply, title.clone()));
                    emit(AgentEvent::ToolSelected {
                        session_id: plan.session_id,
                        turn_id: plan.turn_id,
                        ply: self.next_ply,
                        rationale: format!("{} invoked {}", plan.harness.name, title),
                        raw_output: String::new(),
                        tool_id: id.to_string(),
                        tool_name: title,
                        tool_input: update
                            .get("rawInput")
                            .map(Value::to_string)
                            .unwrap_or_default(),
                    })?;
                    self.next_ply += 1;
                }
                if matches!(status, "completed" | "failed" | "cancelled") {
                    if let Some((ply, title)) = self.tools.get(id) {
                        let observation = update
                            .get("rawOutput")
                            .filter(|output| !output.is_null())
                            .map(|output| {
                                output
                                    .as_str()
                                    .map(str::to_string)
                                    .unwrap_or_else(|| output.to_string())
                            })
                            .or_else(|| extract_tool_update_content(update.get("content")))
                            .unwrap_or_else(|| format!("Status: {status}"));
                        emit(AgentEvent::ToolResultProduced {
                            session_id: plan.session_id,
                            turn_id: plan.turn_id,
                            ply: *ply,
                            tool_id: id.to_string(),
                            tool_name: title.clone(),
                            observation,
                            checkpoint: TurnCheckpoint {
                                runtime: None,
                                observations: Vec::new(),
                                next_ply: *ply + 1,
                            },
                        })?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl AcpMcpBridge {
    fn handle_request(
        &mut self,
        app: &RuntimeContext,
        client: &AcpClient,
        request: AcpIncomingRequest,
    ) {
        let Some(registration) = self
            .registration
            .as_ref()
            .filter(|reg| self.via_acp && !*reg.scope.closed.borrow())
        else {
            let _ = client.send_error(
                request.id,
                -32601,
                "MCP over ACP is unavailable on this connection.",
            );
            return;
        };
        match request.method.as_str() {
            "mcp/connect"
                if request.params["serverId"] == "daily" && self.connections.len() < 16 =>
            {
                let id = format!("daily-{}", crate::util::unique_stamp());
                self.connections.insert(id.clone());
                let _ = client.send_response(request.id, json!({"connectionId": id}));
            }
            "mcp/disconnect" | "mcp/message" => {
                let id = request.params["connectionId"].as_str().unwrap_or_default();
                if !self.connections.contains(id) {
                    let _ = client.send_error(request.id, -32602, "Unknown MCP connection.");
                    return;
                }
                if request.method == "mcp/disconnect" {
                    self.connections.remove(id);
                    let _ = client.send_response(request.id, json!({}));
                    return;
                }
                let message = json!({
                    "jsonrpc": "2.0",
                    "id": request.id,
                    "method": request.params["method"],
                    "params": request.params["params"],
                });
                let app = app.clone();
                let scope = registration.scope.clone();
                let client = client.clone();
                tokio::spawn(async move {
                    let reply = crate::mcp::handle_jsonrpc_message(&app, &scope, message).await;
                    let reply = reply.unwrap_or_default();
                    if let Some(error) = reply.get("error") {
                        let _ = client.send_error(
                            request.id,
                            -32000,
                            error["message"].as_str().unwrap_or("MCP request failed."),
                        );
                    } else {
                        let _ = client.send_response(request.id, reply["result"].clone());
                    }
                });
            }
            _ => {
                let _ = client.send_error(request.id, -32601, "Unsupported ACP client method.");
            }
        }
    }
}

pub(super) async fn initialize(
    client: &AcpClient,
    kind: HarnessKind,
) -> Result<(AcpProtocol, Value), String> {
    let requested = preferred_protocol_version(kind);
    let info = json!({"name": "daily", "title": "Daily", "version": env!("CARGO_PKG_VERSION")});
    let params = if requested == 1 {
        json!({"protocolVersion": 1, "clientInfo": info, "clientCapabilities": {}})
    } else {
        json!({"protocolVersion": 2, "info": info, "capabilities": {}})
    };
    let result = client.request("initialize", params, INIT_TIMEOUT).await?;
    match result["protocolVersion"].as_u64() {
        Some(1) => Ok((AcpProtocol::V1, result)),
        Some(2) if requested == 2 => Ok((AcpProtocol::V2, result)),
        _ => Err("The ACP Agent selected an unsupported protocol version.".into()),
    }
}
