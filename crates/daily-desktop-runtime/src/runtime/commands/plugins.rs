use crate::agent::{AgentStore, AppSnapshot};
use crate::error::{CoreError, CoreResult};
use crate::plugins::rpc::{dispatch_plugin_host_rpc, plugin_rpc_payload_limit};
use crate::plugins::{
    InstallLocalDevPluginInput, InstallPluginInput, PluginIdInput, PluginSnapshot,
    SavePluginSettingsInput,
};
use crate::runtime::context::RuntimeContext;
use crate::runtime::events::mutate_state;
use serde::Deserialize;
use serde_json::Value;
#[cfg(feature = "native-plugins")]
use std::path::PathBuf;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PluginHostRpcInput {
    pub(crate) plugin_id: String,
    pub(crate) method: String,
    #[serde(default)]
    pub(crate) payload: Value,
}

pub(crate) fn list_plugins(state: &AgentStore) -> Result<PluginSnapshot, String> {
    state
        .state
        .lock()
        .map(|state| state.plugins.snapshot())
        .map_err(|_| "Application state is unavailable.".to_string())
}

pub(crate) fn install_plugin(
    app: RuntimeContext,
    input: InstallPluginInput,
    state: &AgentStore,
) -> Result<AppSnapshot, String> {
    mutate_state(&app, state, |store| store.install_plugin(input))
}

pub(crate) fn install_local_dev_plugin(
    app: RuntimeContext,
    input: InstallLocalDevPluginInput,
    state: &AgentStore,
) -> Result<AppSnapshot, String> {
    mutate_state(&app, state, |store| store.install_local_dev_plugin(input))
}

pub(crate) fn uninstall_plugin(
    app: RuntimeContext,
    input: PluginIdInput,
    state: &AgentStore,
) -> Result<AppSnapshot, String> {
    mutate_state(&app, state, |store| store.uninstall_plugin(input))
}

pub(crate) fn enable_plugin(
    app: RuntimeContext,
    input: PluginIdInput,
    state: &AgentStore,
) -> Result<AppSnapshot, String> {
    mutate_state(&app, state, |store| store.enable_plugin(input))
}

pub(crate) fn disable_plugin(
    app: RuntimeContext,
    input: PluginIdInput,
    state: &AgentStore,
) -> Result<AppSnapshot, String> {
    mutate_state(&app, state, |store| store.disable_plugin(input))
}

pub(crate) fn save_plugin_settings(
    app: RuntimeContext,
    input: SavePluginSettingsInput,
    state: &AgentStore,
) -> Result<AppSnapshot, String> {
    mutate_state(&app, state, |store| store.save_plugin_settings(input))
}

pub(crate) fn reload_plugins(
    app: RuntimeContext,
    state: &AgentStore,
) -> Result<AppSnapshot, String> {
    let project_root = state.project_root.clone();
    mutate_state(&app, state, |store| store.reload_plugins(&project_root))
}

/// Resolves the canonical plugin root directory and declared entry path for a native plugin.
#[cfg(feature = "native-plugins")]
pub(crate) fn resolve_plugin_entry(
    plugin_id: &str,
    state: &AgentStore,
) -> Result<(PathBuf, String), String> {
    let (manifest, manifest_path) = {
        let app_state = state
            .state
            .lock()
            .map_err(|_| "Application state is unavailable.".to_string())?;
        let manifest = app_state.plugins.manifest_for(plugin_id)?;
        if !manifest.enabled {
            return Err(format!("Plugin {} is disabled.", manifest.identifier));
        }
        let manifest_path = app_state
            .plugins
            .local_dev_manifest_path(&manifest.identifier);
        (manifest, manifest_path)
    };

    let entry = manifest
        .entry
        .ok_or_else(|| format!("Plugin {} does not declare an entry.", manifest.identifier))?;
    let manifest_path = manifest_path.ok_or_else(|| {
        format!(
            "Plugin {} does not have a local manifest path.",
            manifest.identifier
        )
    })?;
    let root = manifest_path
        .parent()
        .ok_or_else(|| "Local plugin manifest path is missing a parent directory.".to_string())?;
    let root = root.canonicalize().map_err(|error| {
        format!(
            "Failed to resolve local plugin directory {}: {error}",
            root.display()
        )
    })?;
    Ok((root, entry))
}

pub(crate) async fn plugin_host_rpc(
    app: RuntimeContext,
    input: PluginHostRpcInput,
    _state: &AgentStore,
) -> CoreResult<Value> {
    let limit = plugin_rpc_payload_limit(input.method.as_str());
    #[cfg(feature = "native-plugins")]
    let limit = if input.plugin_id == "daily.trading_timeline"
        && input.method == "storage.set"
        && input.payload["key"] == "timeline.state.v1"
    {
        // Timeline updates replace its state document. Storage still bounds the final file size.
        crate::limits::FILE_WRITE_PLUGIN_RPC_PAYLOAD_LIMIT_BYTES
    } else {
        limit
    };
    if serde_json::to_string(&input.payload)
        .map(|payload| payload.len() > limit)
        .unwrap_or(true)
    {
        return Err(CoreError::PayloadTooLarge(format!(
            "Plugin RPC payload is too large for {}.",
            input.method
        )));
    }
    dispatch_plugin_host_rpc(app.store.clone(), input, Some(app.emit_event.clone())).await
}
