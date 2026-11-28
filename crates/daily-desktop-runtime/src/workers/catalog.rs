//! Worker catalog, role lookup, authorization, and runtime profile resolution.

use super::*;

pub(crate) fn register(store: &AgentStore, owner: &str, payload: Value) -> Result<Value, String> {
    if owner == CUSTOM {
        return Err("Reserved worker identity.".into());
    }
    let roles: Vec<WorkerRole> = serde_json::from_value(payload).map_err(err)?;
    if roles.len() > 64
        || roles.iter().any(|r| {
            r.id.is_empty()
                || r.id.len() > 80
                || !r.id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                || r.name.is_empty()
                || r.targets.len() > 2000
                || r.targets
                    .iter()
                    .any(|t| t.id.is_empty() || t.id.len() > 256)
        })
    {
        return Err("Invalid worker catalog.".into());
    }
    store
        .worker_catalog
        .lock()
        .map_err(err)?
        .insert(owner.into(), roles);
    Ok(Value::Null)
}
pub(super) fn catalog(store: &AgentStore) -> Result<BTreeMap<String, Vec<WorkerRole>>, String> {
    let state = store.state.lock().map_err(err)?;
    let mut roles = store.worker_catalog.lock().map_err(err)?.clone();
    roles.retain(|owner, _| {
        state
            .plugins
            .manifest_for(owner)
            .is_ok_and(|p| p.enabled && !has_managed_worker(&p))
    });
    for plugin in state
        .plugins
        .installed_manifests()
        .into_iter()
        .filter(|plugin| plugin.enabled && has_managed_worker(plugin))
    {
        let details = plugin
            .contributes
            .tools()
            .iter()
            .map(|tool| tool.title.as_str())
            .chain(
                plugin
                    .contributes
                    .skills()
                    .iter()
                    .map(|skill| skill.name.as_str()),
            )
            .take(20)
            .collect::<Vec<_>>()
            .join(", ");
        roles.insert(
            plugin.identifier,
            vec![WorkerRole {
                id: PLUGIN_AGENT_ROLE.into(),
                name: plugin.name,
                description: format!("{} Capabilities: {details}", plugin.description),
                targets: Vec::new(),
            }],
        );
    }
    roles.insert(
        CUSTOM.into(),
        state
            .agent_apps
            .iter()
            .filter(|a| a.id != 1)
            .map(|a| WorkerRole {
                id: a.id.to_string(),
                name: a.name.clone(),
                description: a.system_prompt.chars().take(400).collect(),
                targets: vec![],
            })
            .collect(),
    );
    Ok(roles)
}

pub(super) fn has_managed_worker(plugin: &crate::plugins::PluginManifestView) -> bool {
    !plugin.contributes.tools().is_empty() || !plugin.contributes.skills().is_empty()
}
pub(crate) fn directory(store: &AgentStore) -> Result<Value, String> {
    Ok(json!(catalog(store)?))
}
pub(super) fn authorize(store: &AgentStore, owner: &str) -> Result<(), String> {
    if owner == CUSTOM
        || store
            .state
            .lock()
            .map_err(err)?
            .plugins
            .manifest_for(owner)
            .is_ok_and(|p| p.enabled)
    {
        Ok(())
    } else {
        Err("Plugin is unavailable.".into())
    }
}

pub(super) fn role_for(store: &AgentStore, owner: &str, role: &str) -> Result<WorkerRole, String> {
    catalog(store)?
        .remove(owner)
        .and_then(|roles| roles.into_iter().find(|r| r.id == role))
        .ok_or("Worker is unavailable.".into())
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkerRuntimeOverride {
    harness_id: String,
    model: String,
    auth_config_id: Option<String>,
    thought_level: Option<String>,
}

pub(crate) fn set_runtime(store: &AgentStore, input: Value) -> Result<Value, String> {
    let owner = text(&input, "owner")?;
    role_for(store, owner, PLUGIN_AGENT_ROLE)?;
    if input["runtime"].is_null() {
        store.tasks.transaction(|db| {
            db.execute("DELETE FROM worker_runtime WHERE owner=?", [owner])
                .map(|_| Value::Null)
                .map_err(err)
        })
    } else {
        let runtime: WorkerRuntimeOverride =
            serde_json::from_value(input["runtime"].clone()).map_err(err)?;
        let state = store.state.lock().map_err(err)?;
        let mut profile = state
            .agent_apps
            .iter()
            .find(|agent| agent.id == 1)
            .cloned()
            .ok_or("The workspace Router is unavailable.")?;
        apply_runtime_override(&state, &runtime, &mut profile)?;
        drop(state);
        let value = serde_json::to_string(&runtime).map_err(err)?;
        store.tasks.transaction(|db| db.execute(
            "INSERT INTO worker_runtime(owner,config) VALUES(?,?) ON CONFLICT(owner) DO UPDATE SET config=excluded.config",
            params![owner, value],
        ).map(|_| Value::Null).map_err(err))
    }
}

pub(crate) fn get_runtime(store: &AgentStore, input: Value) -> Result<Value, String> {
    let owner = text(&input, "owner")?;
    role_for(store, owner, PLUGIN_AGENT_ROLE)?;
    store.tasks.query(|db| {
        db.query_row(
            "SELECT config FROM worker_runtime WHERE owner=?",
            [owner],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(err)?
        .map_or(Ok(Value::Null), |value| {
            serde_json::from_str(&value).map_err(err)
        })
    })
}

fn apply_runtime_override(
    state: &crate::state::AppState,
    runtime: &WorkerRuntimeOverride,
    profile: &mut crate::agent::AgentAppConfig,
) -> Result<(), String> {
    let harness = state
        .settings
        .effective
        .harnesses
        .iter()
        .find(|h| h.id == runtime.harness_id)
        .ok_or("The Worker harness is unavailable.")?;
    if runtime.model.trim().is_empty()
        || runtime.model.len() > 512
        || runtime
            .thought_level
            .as_ref()
            .is_some_and(|level| level.len() > 128)
    {
        return Err("Select a valid Worker model and thinking level.".into());
    }
    profile.harness_id = harness.id.clone();
    profile.harness_kind = harness.kind;
    profile.model = runtime.model.clone();
    profile.thought_level = runtime
        .thought_level
        .clone()
        .or_else(|| harness.default_thought_level.clone());
    if !harness.kind.is_acp() {
        let id = runtime
            .auth_config_id
            .as_deref()
            .unwrap_or(&state.model_config.auth_config_id);
        if !state
            .model_config
            .auth_configs
            .iter()
            .any(|auth| auth.id == id)
        {
            return Err("The Worker model provider is unavailable.".into());
        }
        profile.auth_config_id = id.into();
    }
    Ok(())
}

pub(super) fn worker_profile(
    store: &AgentStore,
    owner: &str,
    role: &WorkerRole,
    parent: Option<u64>,
) -> Result<crate::agent::AgentAppConfig, String> {
    let runtime = store
        .tasks
        .query(|db| {
            db.query_row(
                "SELECT config FROM worker_runtime WHERE owner=?",
                [owner],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(err)
        })?
        .map(|value| serde_json::from_str::<WorkerRuntimeOverride>(&value).map_err(err))
        .transpose()?;
    let state = store.state.lock().map_err(err)?;
    if owner == CUSTOM {
        return state
            .agent_apps
            .iter()
            .find(|agent| agent.id.to_string() == role.id)
            .cloned()
            .ok_or_else(|| "Worker no longer exists.".into());
    }
    let mut profile = state
        .agent_apps
        .iter()
        .find(|agent| agent.id == 1)
        .cloned()
        .ok_or("The workspace Router is unavailable.")?;
    if let Some(session) = parent.and_then(|id| state.session(id)) {
        crate::agent::turn::start::apply_session_profile(&state, session, &mut profile);
    } else if let Some(harness) = state
        .settings
        .effective
        .harnesses
        .iter()
        .find(|harness| harness.id == state.settings.effective.default_harness_id)
    {
        profile.harness_id = harness.id.clone();
        profile.harness_kind = harness.kind;
        profile.model = if harness.kind.is_acp() {
            harness.default_model.clone()
        } else {
            state.model_config.model.clone()
        };
        profile.auth_config_id = state.model_config.auth_config_id.clone();
        profile.thought_level = harness.default_thought_level.clone();
    }
    if let Some(runtime) = runtime {
        apply_runtime_override(&state, &runtime, &mut profile)?;
    }
    profile.name = role.name.clone();
    profile.system_prompt = format!("Complete the assigned work for the {} plugin.", role.name);
    profile.mounted_plugin_ids = vec![owner.into()];
    profile.permission_mode = crate::harness::HarnessPermissionMode::Supervised;
    profile.on_start_hook = Default::default();
    profile.on_finish_hook = Default::default();
    Ok(profile)
}
