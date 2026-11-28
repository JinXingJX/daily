use crate::agent::{apply_event, AgentEvent, AgentStore, AppSnapshot};
use crate::harness::{
    check_harnesses_availability, DeleteHarnessConfigInput, HarnessAvailabilityView,
    HarnessStatusView, ProbeHarnessInput, RespondHarnessInteractionInput, SaveHarnessConfigInput,
    SetDefaultHarnessInput, SetSessionRuntimeInput,
};
use crate::runtime::context::RuntimeContext;
use crate::runtime::events::mutate_state;
use crate::settings::{
    apply_probe_to_harness, delete_auth_settings, delete_harness_config, load_settings,
    load_settings_scopes, save_auth_settings, save_codex_auth_settings, save_harness_config,
    save_settings_file, set_default_harness, update_harness_runtime_defaults,
    DeleteAuthSettingsInput, SaveAuthSettingsInput, SaveCodexAuthSettingsInput,
    SaveSettingsFileInput, SettingsScopeView,
};
use crate::skills::ProjectedSkillView;
use crate::{model, settings};
use serde_json::Value;

pub(crate) fn apply_loaded_settings(
    app: &RuntimeContext,
    store: &AgentStore,
    loaded: settings::LoadedSettings,
) -> Result<AppSnapshot, String> {
    mutate_state(app, store, |state| {
        apply_event(
            state,
            AgentEvent::SettingsApplied {
                agent_config: loaded.agent,
                model_config: Box::new(loaded.model),
                settings: Box::new(loaded.view),
            },
        );
        Ok(())
    })
}

pub(crate) fn get_app_snapshot(state: &AgentStore) -> Result<AppSnapshot, String> {
    state
        .state
        .lock()
        .map(|state| state.snapshot())
        .map_err(|_| "Application state is unavailable.".to_string())
}

pub(crate) fn reload_settings(
    app: RuntimeContext,
    state: &AgentStore,
) -> Result<AppSnapshot, String> {
    let loaded = load_settings(&state.project_root)?;
    apply_loaded_settings(&app, state, loaded)
}

pub(crate) fn get_codex_auth_status(
    input: model::codex::StartCodexLoginInput,
    state: &AgentStore,
) -> Result<model::codex::CodexAuthStatusView, String> {
    let codex_home = input.codex_home.or_else(|| {
        state
            .state
            .lock()
            .ok()
            .and_then(|state| state.model_config.selected_auth_config().codex_home)
    });
    Ok(model::codex::codex_auth_status(codex_home.as_deref()))
}

pub(crate) fn save_codex_auth_settings_content(
    app: RuntimeContext,
    input: SaveCodexAuthSettingsInput,
    state: &AgentStore,
) -> Result<AppSnapshot, String> {
    let loaded = save_codex_auth_settings(&state.project_root, input)?;
    apply_loaded_settings(&app, state, loaded)
}

pub(crate) fn save_auth_settings_content(
    app: RuntimeContext,
    input: SaveAuthSettingsInput,
    state: &AgentStore,
) -> Result<AppSnapshot, String> {
    let loaded = save_auth_settings(&state.project_root, input)?;
    apply_loaded_settings(&app, state, loaded)
}

pub(crate) fn delete_auth_settings_content(
    app: RuntimeContext,
    input: DeleteAuthSettingsInput,
    state: &AgentStore,
) -> Result<AppSnapshot, String> {
    let loaded = delete_auth_settings(&state.project_root, input)?;
    apply_loaded_settings(&app, state, loaded)
}

pub(crate) fn save_harness_config_content(
    app: RuntimeContext,
    input: SaveHarnessConfigInput,
    state: &AgentStore,
) -> Result<AppSnapshot, String> {
    let loaded = save_harness_config(&state.project_root, input)?;
    apply_loaded_settings(&app, state, loaded)
}

pub(crate) fn delete_harness_config_content(
    app: RuntimeContext,
    input: DeleteHarnessConfigInput,
    state: &AgentStore,
) -> Result<AppSnapshot, String> {
    let loaded = delete_harness_config(&state.project_root, input)?;
    apply_loaded_settings(&app, state, loaded)
}

pub(crate) async fn probe_harness(
    app: RuntimeContext,
    input: ProbeHarnessInput,
    state: &AgentStore,
) -> Result<HarnessStatusView, String> {
    let config = state
        .state
        .lock()
        .map_err(|_| "Application state is unavailable.".to_string())?
        .settings
        .effective
        .harnesses
        .iter()
        .find(|h| h.id == input.harness_id)
        .cloned()
        .ok_or_else(|| format!("Harness '{}' was not found.", input.harness_id))?;
    let status = crate::harness::probe_harness(&app, &config).await;
    if let Ok(Some(loaded)) = apply_probe_to_harness(&state.project_root, &config.id, &status) {
        let _ = apply_loaded_settings(&app, state, loaded);
    }
    Ok(status)
}

pub(crate) fn harness_respond_interaction(
    app: RuntimeContext,
    input: RespondHarnessInteractionInput,
    state: &AgentStore,
) -> Result<Value, String> {
    state.harnesses.respond_interaction(&app, input)
}

pub(crate) fn list_projected_skills(state: &AgentStore) -> Result<Vec<ProjectedSkillView>, String> {
    Ok(crate::skills::sync_projected_skills(state, None)?.skills)
}

pub(crate) fn check_harnesses_availability_cmd(
    state: &AgentStore,
) -> Result<Vec<HarnessAvailabilityView>, String> {
    let harnesses = state
        .state
        .lock()
        .map_err(|_| "Application state is unavailable.".to_string())?
        .settings
        .effective
        .harnesses
        .clone();
    Ok(check_harnesses_availability(&harnesses))
}

pub(crate) fn set_default_harness_content(
    app: RuntimeContext,
    input: SetDefaultHarnessInput,
    state: &AgentStore,
) -> Result<AppSnapshot, String> {
    let loaded = set_default_harness(&state.project_root, &input.harness_id)?;
    apply_loaded_settings(&app, state, loaded)
}

pub(crate) fn set_session_runtime_content(
    app: RuntimeContext,
    input: SetSessionRuntimeInput,
    state: &AgentStore,
) -> Result<AppSnapshot, String> {
    let mut resolved_harness_id = String::new();
    let mut snapshot = mutate_state(&app, state, |app_state| {
        resolved_harness_id = app_state.set_session_runtime(&input)?;
        Ok(())
    })?;
    if input.persist_as_default {
        let thought_patch = input
            .thought_level
            .as_deref()
            .map(|level| (!level.trim().is_empty()).then_some(level.trim()));
        if let Ok(loaded) = update_harness_runtime_defaults(
            &state.project_root,
            &resolved_harness_id,
            input.auth_config_id.as_deref(),
            input.model.as_deref(),
            thought_patch,
            input.permission_mode,
        ) {
            snapshot = apply_loaded_settings(&app, state, loaded)?;
        }
    }
    Ok(snapshot)
}

pub(crate) fn start_codex_login(
    input: model::codex::StartCodexLoginInput,
    state: &AgentStore,
) -> Result<model::codex::CodexLoginStartView, String> {
    let codex_home = input.codex_home.or_else(|| {
        state
            .state
            .lock()
            .ok()
            .and_then(|state| state.model_config.selected_auth_config().codex_home)
    });
    model::codex::start_codex_login(model::codex::StartCodexLoginInput { codex_home })
}

pub(crate) fn get_settings_scopes(state: &AgentStore) -> Result<Vec<SettingsScopeView>, String> {
    load_settings_scopes(&state.project_root)
}

pub(crate) fn save_settings_file_content(
    app: RuntimeContext,
    input: SaveSettingsFileInput,
    state: &AgentStore,
) -> Result<AppSnapshot, String> {
    let loaded = save_settings_file(&state.project_root, input)?;
    apply_loaded_settings(&app, state, loaded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::sync::Mutex;

    static HOME_LOCK: Mutex<()> = Mutex::new(());

    struct HomeGuard {
        previous: Option<OsString>,
        temp_home: PathBuf,
    }

    impl HomeGuard {
        fn new() -> Self {
            let temp_home = std::env::temp_dir().join(format!(
                "daily-settings-cmd-test-{}",
                crate::util::unique_stamp()
            ));
            std::fs::create_dir_all(temp_home.join(".daily")).unwrap();
            let previous = std::env::var_os("HOME");
            std::env::set_var("HOME", &temp_home);
            Self {
                previous,
                temp_home,
            }
        }

        fn settings_path(&self) -> PathBuf {
            self.temp_home.join(".daily/settings.json")
        }
    }

    impl Drop for HomeGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var("HOME", value),
                None => std::env::remove_var("HOME"),
            }
            let _ = std::fs::remove_dir_all(&self.temp_home);
        }
    }

    #[test]
    fn harness_probe_sync_updates_models_preserves_valid_default_and_skips_noop_writes() {
        let _lock = HOME_LOCK.lock().unwrap();
        let home = HomeGuard::new();
        let runtime = crate::DailyRuntime::test_runtime();

        // Built-in harness cannot be deleted.
        assert!(delete_harness_config(
            runtime.project_root(),
            DeleteHarnessConfigInput {
                id: crate::harness::DEFAULT_ANTIGRAVITY_HARNESS_ID.into()
            }
        )
        .is_err());

        // 1. Seed Antigravity ACP harness with one model.
        let mut agy = crate::harness::default_harnesses()
            .into_iter()
            .find(|h| h.id == crate::harness::DEFAULT_ANTIGRAVITY_HARNESS_ID)
            .unwrap();
        agy.models = vec!["gemini-pro".into()];
        agy.default_model = "gemini-pro".into();
        let initial = save_harness_config(
            runtime.project_root(),
            SaveHarnessConfigInput {
                config: agy.clone(),
            },
        )
        .unwrap();
        apply_loaded_settings(&runtime.handle, runtime.store(), initial).unwrap();

        // 2. Probe adds models + thought levels while preserving valid default.
        let status = HarnessStatusView {
            id: agy.id.clone(),
            kind: agy.kind,
            available: true,
            authenticated: true,
            binary_path: Some("/usr/local/bin/agy".into()),
            version: Some("1.5.0".into()),
            agent_name: Some("Antigravity".into()),
            models: vec![
                "claude-sonnet".into(),
                "gemini-pro".into(),
                "gpt-oss-120b".into(),
            ],
            default_model: Some("claude-sonnet".into()),
            thought_levels: vec!["low".into(), "high".into()],
            default_thought_level: Some("high".into()),
            supports_mcp_acp: true,
            supports_mcp_http: true,
            auth_url: None,
            error: None,
        };
        let loaded = apply_probe_to_harness(runtime.project_root(), &agy.id, &status)
            .unwrap()
            .expect("probe should update harness models");
        let saved = loaded
            .view
            .effective
            .harnesses
            .iter()
            .find(|h| h.id == agy.id)
            .unwrap();
        assert_eq!(
            saved.models,
            vec!["claude-sonnet", "gemini-pro", "gpt-oss-120b"]
        );
        assert_eq!(saved.default_model, "gemini-pro");
        assert_eq!(saved.thought_levels, vec!["low", "high"]);
        assert_eq!(saved.default_thought_level.as_deref(), Some("high"));

        // 3. Re-probing with identical catalog skips writing settings.json.
        let before = std::fs::read_to_string(home.settings_path()).unwrap();
        let unchanged = apply_probe_to_harness(runtime.project_root(), &agy.id, &status).unwrap();
        assert!(unchanged.is_none());
        assert_eq!(
            std::fs::read_to_string(home.settings_path()).unwrap(),
            before
        );

        // 4. Removed default falls back to probed default.
        let next_status = HarnessStatusView {
            models: vec!["claude-sonnet".into(), "gemini-4-carbon".into()],
            default_model: Some("gemini-4-carbon".into()),
            ..status
        };
        let updated = apply_probe_to_harness(runtime.project_root(), &agy.id, &next_status)
            .unwrap()
            .expect("probe should update default model");
        let saved = updated
            .view
            .effective
            .harnesses
            .iter()
            .find(|h| h.id == agy.id)
            .unwrap();
        assert_eq!(saved.default_model, "gemini-4-carbon");
        let _ = std::fs::remove_dir_all(runtime.project_root());
    }

    #[test]
    fn set_session_runtime_scopes_current_chat_and_persists_defaults_for_new_chats() {
        use crate::agent::types::WorkspaceNodeKind;
        use crate::agent::{CreateWorkspaceNodeInput, OpenSessionInput};

        let _lock = HOME_LOCK.lock().unwrap();
        let _home = HomeGuard::new();
        let runtime = crate::DailyRuntime::test_runtime();

        // Preset thought levels are seeded on every default harness.
        let avail = check_harnesses_availability_cmd(runtime.store()).unwrap();
        assert!(avail
            .iter()
            .any(|item| item.id == crate::harness::DEFAULT_NATIVE_HARNESS_ID && item.binary_found));
        let initial_snapshot = runtime.store().state.lock().unwrap().snapshot();
        assert_eq!(
            initial_snapshot.settings.effective.default_harness_id,
            crate::harness::DEFAULT_NATIVE_HARNESS_ID
        );
        for harness in &initial_snapshot.settings.effective.harnesses {
            assert_eq!(
                harness.thought_levels,
                vec!["low", "medium", "high", "extra_high"]
            );
        }

        // Create two sessions initially inheriting Daily Native.
        let root_id = initial_snapshot.workspace.root_id;
        let snap_after_first = crate::runtime::commands::workspace::create_workspace_node(
            runtime.handle.clone(),
            CreateWorkspaceNodeInput {
                parent_id: root_id,
                kind: WorkspaceNodeKind::Session,
                name: "First chat".into(),
                project_id: None,
                checkout_id: None,
                plugin_id: None,
            },
            runtime.store(),
        )
        .unwrap();
        let first_session_id = snap_after_first.active_session.unwrap().id;

        let snap_after_second = crate::runtime::commands::workspace::create_workspace_node(
            runtime.handle.clone(),
            CreateWorkspaceNodeInput {
                parent_id: root_id,
                kind: WorkspaceNodeKind::Session,
                name: "Second chat".into(),
                project_id: None,
                checkout_id: None,
                plugin_id: None,
            },
            runtime.store(),
        )
        .unwrap();
        let second_session_id = snap_after_second.active_session.unwrap().id;

        // Switch Second chat to Antigravity ACP + model + extra_high with persist_as_default=true.
        let snap = set_session_runtime_content(
            runtime.handle.clone(),
            SetSessionRuntimeInput {
                session_id: second_session_id,
                harness_id: Some(crate::harness::DEFAULT_ANTIGRAVITY_HARNESS_ID.into()),
                auth_config_id: None,
                model: Some("gemini-pro".into()),
                thought_level: Some("extra_high".into()),
                permission_mode: Some(crate::harness::HarnessPermissionMode::AutoAcceptEdits),
                persist_as_default: true,
            },
            runtime.store(),
        )
        .unwrap();

        assert_eq!(
            snap.settings.effective.default_harness_id,
            crate::harness::DEFAULT_ANTIGRAVITY_HARNESS_ID
        );
        let active = snap.active_session.unwrap();
        assert_eq!(active.id, second_session_id);
        assert_eq!(
            active.harness_id.as_deref(),
            Some(crate::harness::DEFAULT_ANTIGRAVITY_HARNESS_ID)
        );
        assert_eq!(active.model.as_deref(), Some("gemini-pro"));
        assert_eq!(active.thought_level.as_deref(), Some("extra_high"));
        assert_eq!(
            active.permission_mode,
            Some(crate::harness::HarnessPermissionMode::AutoAcceptEdits)
        );

        // First chat must retain its original Daily Native stamp (no cross-chat mutation).
        let first_snap = crate::runtime::commands::workspace::open_session(
            runtime.handle.clone(),
            OpenSessionInput {
                session_id: first_session_id,
            },
            runtime.store(),
        )
        .unwrap();
        let first_session = first_snap.active_session.unwrap();
        assert_eq!(
            first_session.harness_id.as_deref(),
            Some(crate::harness::DEFAULT_NATIVE_HARNESS_ID)
        );

        // A newly created third chat inherits the updated defaults.
        let snap_after_third = crate::runtime::commands::workspace::create_workspace_node(
            runtime.handle.clone(),
            CreateWorkspaceNodeInput {
                parent_id: root_id,
                kind: WorkspaceNodeKind::Session,
                name: "Third chat".into(),
                project_id: None,
                checkout_id: None,
                plugin_id: None,
            },
            runtime.store(),
        )
        .unwrap();
        let third_session = snap_after_third.active_session.unwrap();
        assert_eq!(
            third_session.harness_id.as_deref(),
            Some(crate::harness::DEFAULT_ANTIGRAVITY_HARNESS_ID)
        );
        assert_eq!(third_session.model.as_deref(), Some("gemini-pro"));
        assert_eq!(third_session.thought_level.as_deref(), Some("extra_high"));
        assert_eq!(
            third_session.permission_mode,
            Some(crate::harness::HarnessPermissionMode::AutoAcceptEdits)
        );

        // Explicit set_default_harness switches the workspace default cleanly.
        let reset_snap = set_default_harness_content(
            runtime.handle.clone(),
            SetDefaultHarnessInput {
                harness_id: crate::harness::DEFAULT_NATIVE_HARNESS_ID.into(),
            },
            runtime.store(),
        )
        .unwrap();
        assert_eq!(
            reset_snap.settings.effective.default_harness_id,
            crate::harness::DEFAULT_NATIVE_HARNESS_ID
        );

        let _ = std::fs::remove_dir_all(runtime.project_root());
    }

    #[test]
    fn workspace_snapshot_redacts_api_keys_and_omits_raw_scopes_while_get_settings_scopes_loads_on_demand(
    ) {
        let _lock = HOME_LOCK.lock().unwrap();
        let _home = HomeGuard::new();
        let runtime = crate::runtime::DailyRuntime::test_runtime();
        let secret = "sk-super-secret-value-never-in-snapshot";
        let local_path = runtime.project_root().join(".daily/settings.local.json");
        std::fs::create_dir_all(local_path.parent().unwrap()).unwrap();
        std::fs::write(
            &local_path,
            serde_json::to_string_pretty(&serde_json::json!({
                "auth": {
                    "selectedAuthConfigId": "openai-local",
                    "configs": [{
                        "id": "openai-local",
                        "name": "OpenAI",
                        "providerKind": "open_ai_compatible",
                        "baseUrl": "https://api.openai.com/v1",
                        "codexHome": null,
                        "models": ["gpt-4.1"],
                        "defaultModel": "gpt-4.1",
                        "apiKey": secret
                    }]
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let snapshot = reload_settings(runtime.handle.clone(), runtime.store()).unwrap();
        let serialized = serde_json::to_value(&snapshot).unwrap();
        assert!(
            serialized["settings"].get("scopes").is_none(),
            "AppSnapshot.settings must omit raw scope files"
        );
        assert!(
            !serialized.to_string().contains(secret),
            "AppSnapshot must never expose raw apiKey secrets"
        );
        let auth_entry = serialized["settings"]["effective"]["model"]["authConfigs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == "openai-local")
            .unwrap();
        assert_eq!(auth_entry["apiKeySet"], true);
        assert!(auth_entry.get("apiKey").is_none());

        let scopes = get_settings_scopes(runtime.store()).unwrap();
        assert_eq!(scopes.len(), 3);
        let local_scope = scopes
            .iter()
            .find(|scope| scope.scope == crate::settings::SettingsScope::Local)
            .unwrap();
        assert!(local_scope.exists);
        assert!(local_scope.content.contains(secret));

        let _ = std::fs::remove_dir_all(runtime.project_root());
    }
}
