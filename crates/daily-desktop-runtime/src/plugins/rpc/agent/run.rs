//! `agent.list` and shared async-tool resume helpers for `agent.task.*`.
use super::*;

pub(crate) fn plugin_agent_list(state: &AgentStore) -> Result<Value, String> {
    let app_state = state
        .state
        .lock()
        .map_err(|_| "Application state is unavailable.".to_string())?;
    Ok(json!({
        "agents": app_state.agent_apps.iter().map(|agent| {
            json!({
                "id": agent.id,
                "name": agent.name,
                "providerKind": agent.provider_kind,
                "authConfigId": agent.auth_config_id,
                "model": agent.model,
            })
        }).collect::<Vec<_>>()
    }))
}

pub(crate) type PendingPluginAgentTool = crate::agent::types::PendingAsyncToolState;

pub(crate) fn plugin_resume_observation(ok: bool, result: &Value) -> Result<String, String> {
    let payload = serde_json::to_string_pretty(result)
        .map_err(|error| format!("Failed to serialize plugin agent resume result: {error}"))?;
    if ok {
        Ok(format!("The async tool completed. Result:\n{payload}"))
    } else {
        Ok(format!(
            "The async tool did not complete successfully. Feedback:\n{payload}"
        ))
    }
}
