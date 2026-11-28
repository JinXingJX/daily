//! Live ACP harness probing: binary check, `initialize`, auth handshake, and model discovery.

use super::acp_client::{parse_session_models, AcpClient};
use super::acp_harness::{initialize, AcpProtocol, AUTH_TIMEOUT, SESSION_TIMEOUT};
use super::quirks::{classify_init_error, missing_binary_hint, pick_auth_method};
use super::{resolve_executable, HarnessConfig, HarnessStatusView};
use crate::runtime::context::RuntimeContext;
use serde_json::{json, Value};

/// Probes an Agent Harness: checks executable availability, negotiates ACP `initialize`,
/// performs authentication handshake if advertised, and discovers live models + thought levels.
pub(crate) async fn probe_harness(
    app: &RuntimeContext,
    config: &HarnessConfig,
) -> HarnessStatusView {
    if !config.kind.is_acp() {
        let (models, default_model) = app
            .store
            .state
            .lock()
            .ok()
            .map(|state| {
                let auth = state.model_config.selected_auth_config();
                (auth.models, Some(auth.default_model))
            })
            .unwrap_or_default();
        return HarnessStatusView {
            available: true,
            authenticated: true,
            version: Some(env!("CARGO_PKG_VERSION").into()),
            agent_name: Some("Daily Native".into()),
            models,
            default_model,
            thought_levels: Vec::new(),
            default_thought_level: None,
            ..HarnessStatusView::from_config(config)
        };
    }

    let Some(binary) = resolve_executable(&config.command) else {
        return HarnessStatusView {
            error: Some(missing_binary_hint(config)),
            ..HarnessStatusView::from_config(config)
        };
    };

    let mut status = HarnessStatusView::from_config(config);
    status.binary_path = Some(binary.display().to_string());
    let cwd = app.store.project_root.clone();

    let (client, mut _incoming_rx, mut _notif_rx) =
        match AcpClient::spawn(&binary, &config.args, &cwd, &config.env) {
            Ok(spawned) => spawned,
            Err(error) => {
                status.error = Some(error);
                return status;
            }
        };

    let (protocol, init_result) = match initialize(&client, config.kind).await {
        Ok(res) => res,
        Err(error) => {
            let diag = client.diagnostics_summary();
            status.auth_url = client.extract_auth_url();
            client.shutdown();
            status.error = Some(classify_init_error(config.kind, &error, &diag));
            return status;
        }
    };

    let info = match protocol {
        AcpProtocol::V1 => &init_result["agentInfo"],
        AcpProtocol::V2 => &init_result["info"],
    };
    status.available = true;
    status.agent_name = info
        .get("title")
        .or_else(|| info.get("name"))
        .and_then(Value::as_str)
        .map(str::to_string);
    status.version = info["version"].as_str().map(str::to_string);
    status.supports_mcp_acp = protocol.mcp_capability(&init_result, "acp");
    status.supports_mcp_http = protocol.mcp_capability(&init_result, "http");

    if let Some(method_id) = pick_auth_method(protocol, config.kind, &init_result) {
        if let Err(error) = client
            .request(
                protocol.auth_method(),
                json!({ "methodId": method_id }),
                AUTH_TIMEOUT,
            )
            .await
        {
            status.auth_url = client.extract_auth_url();
            client.shutdown();
            status.error = Some(error);
            return status;
        }
    }

    let session_result = client
        .request(
            "session/new",
            json!({
                "cwd": cwd.display().to_string(),
                "mcpServers": []
            }),
            SESSION_TIMEOUT,
        )
        .await;

    status.auth_url = client.extract_auth_url();
    client.shutdown();

    match session_result {
        Ok(res) => {
            let catalog = parse_session_models(&res);
            status.authenticated = true;
            if !catalog.models.is_empty() {
                status.models = catalog.models;
            }
            if catalog.default_model.is_some() {
                status.default_model = catalog.default_model;
            }
            if !catalog.thought_levels.is_empty() {
                status.thought_levels = catalog.thought_levels;
            }
            if catalog.default_thought_level.is_some() {
                status.default_thought_level = catalog.default_thought_level;
            }
        }
        Err(error) => {
            let looks_unauth = error.to_ascii_lowercase().contains("auth")
                || error.to_ascii_lowercase().contains("login")
                || status.auth_url.is_some();
            status.authenticated = !looks_unauth;
            status.error = Some(error);
        }
    }
    status
}
