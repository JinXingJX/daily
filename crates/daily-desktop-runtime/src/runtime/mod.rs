use crate::agent::AgentStore;
use crate::error::{CoreError, CoreResult};
use crate::net::http::{build_http_client, build_plugin_http_client};
use crate::runtime::commands::plugins::{
    disable_plugin, enable_plugin, install_local_dev_plugin, install_plugin, list_plugins,
    plugin_host_rpc, plugin_media_register, plugin_media_source, plugin_module, reload_plugins,
    save_plugin_settings, uninstall_plugin,
};
use crate::runtime::commands::session::{
    continue_session_turn, plugin_rpc_result, resume_run, retry_session_turn, run_session_turn,
    stop_session_turn,
};
use crate::runtime::commands::workspace::{
    add_project, bind_session_agent, create_agent_app, create_workspace_node, delete_agent_app,
    delete_workspace_node, list_context_roots, move_workspace_node, open_session, remove_project,
    rename_workspace_node, update_agent_app,
};
use crate::runtime::context::RuntimeContext;
use crate::settings::{default_settings, load_settings, LoadedSettings};
use commands::settings::{
    check_harnesses_availability_cmd, delete_auth_settings_content, delete_harness_config_content,
    get_app_snapshot, get_codex_auth_status, get_settings_scopes, harness_respond_interaction,
    list_projected_skills, probe_harness, reload_settings, save_auth_settings_content,
    save_codex_auth_settings_content, save_harness_config_content, save_settings_file_content,
    set_default_harness_content, set_session_runtime_content, start_codex_login,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub(crate) mod commands;
pub(crate) mod context;
pub(crate) mod events;

#[derive(Clone)]
pub struct DailyRuntime {
    pub(crate) handle: RuntimeContext,
}

impl DailyRuntime {
    pub fn new<F>(project_root: PathBuf, emit_event: F) -> Result<Self, String>
    where
        F: Fn(&str, Value) -> Result<(), String> + Send + Sync + 'static,
    {
        let project_root = project_root.canonicalize().map_err(|error| {
            format!(
                "Failed to resolve workspace directory {}: {error}",
                project_root.display()
            )
        })?;
        if !project_root.is_dir() {
            return Err(format!(
                "Workspace path is not a directory: {}",
                project_root.display()
            ));
        }

        let initial_settings = load_settings(&project_root)
            .or_else(|error| {
                eprintln!("Failed to load settings from disk: {error}");
                default_settings(&project_root)
            })
            .map_err(|error| format!("Failed to initialize settings state: {error}"))?;
        Self::with_settings(project_root, initial_settings, emit_event)
    }

    fn with_settings<F>(
        project_root: PathBuf,
        initial_settings: LoadedSettings,
        emit_event: F,
    ) -> Result<Self, String>
    where
        F: Fn(&str, Value) -> Result<(), String> + Send + Sync + 'static,
    {
        let http = build_http_client()?;
        let plugin_http = build_plugin_http_client()?;
        let app_state = crate::state::AppState::seeded(
            &project_root,
            initial_settings.agent,
            initial_settings.model,
            initial_settings.view,
        )
        .map_err(|error| format!("Failed to initialize workspace state: {error}"))?;
        let store = Arc::new(AgentStore {
            capability_handlers: Mutex::new(Default::default()),
            worker_catalog: Mutex::new(Default::default()),
            worker_dispatcher: Mutex::new(None),
            #[cfg(feature = "native-plugins")]
            native_plugin_runner: Default::default(),
            observers: Arc::new(Mutex::new(Default::default())),
            worktree_operations: Arc::new(Mutex::new(())),
            agent_checkpoints: Arc::new(crate::agent_checkpoints::SqliteCheckpointStore::open(
                &project_root,
            )?),
            tasks: crate::tasks::TaskStore::open(&project_root)?,
            terminals: Default::default(),
            mcp: Default::default(),
            harnesses: Default::default(),
            state: Mutex::new(app_state),
            plugin_storage_lock: Mutex::new(()),
            projected_skills_lock: Mutex::new(()),
            plugin_agent_sessions: Mutex::new(Default::default()),
            turn_tasks: Mutex::new(Default::default()),
            http,
            plugin_http,
            project_root,
        });
        Ok(Self {
            handle: RuntimeContext::new(store, Arc::new(emit_event)),
        })
    }

    pub fn project_root(&self) -> &Path {
        &self.handle.store.project_root
    }

    pub fn shutdown(&self) {
        if let Ok(mut dispatcher) = self.handle.store.worker_dispatcher.lock() {
            if let Some(dispatcher) = dispatcher.take() {
                dispatcher.abort();
            }
        }
        #[cfg(feature = "native-plugins")]
        if let Ok(mut runner) = self.handle.store.native_plugin_runner.lock() {
            if let Some(runner) = runner.take() {
                runner.abort();
            }
        }
        if let Ok(turns) = self.handle.store.turn_tasks.lock() {
            for turn in turns.values() {
                turn.stop();
            }
        }
        self.handle.store.harnesses.shutdown_all();
        self.handle.store.mcp.shutdown();
        self.handle.store.terminals.close_all();
    }

    #[cfg(test)]
    pub(crate) fn test_runtime() -> Self {
        // Parallel tests can read the same clock value; the counter keeps roots apart.
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "daily-runtime-test-{}-{}",
            crate::util::unique_stamp(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let settings = crate::settings::default_settings(&root).unwrap();
        Self::with_settings(root, settings, |_, _| Ok(())).unwrap()
    }

    #[cfg(test)]
    pub(crate) fn store(&self) -> &AgentStore {
        &self.handle.store
    }

    pub async fn invoke(&self, method: &str, params: Value) -> CoreResult<Value> {
        crate::workers::start_dispatcher(&self.handle);
        #[cfg(feature = "native-plugins")]
        commands::native_plugins::start_runner(&self.handle);
        dispatch(self.handle.clone(), method, params).await
    }
}

/// Generates the dispatcher and public command list from the same declaration.
macro_rules! desktop_commands {
    ($app:ident, $state:ident, $params:ident; $($name:literal => $call:expr,)+) => {
        /// Names of all commands accepted by [`DailyRuntime::invoke`].
        pub const DESKTOP_COMMANDS: &[&str] = &[$($name),+];

        async fn dispatch($app: RuntimeContext, method: &str, $params: Value) -> CoreResult<Value> {
            let $state = $app.store.clone();
            let $state = &*$state;
            match method {
                $($name => Ok(to_value($call)?),)+
                _ => Err(CoreError::UnknownCommand(format!("Unknown desktop command: {method}"))),
            }
        }
    };
}

desktop_commands! { app, state, params;
    "get_app_snapshot" => get_app_snapshot(state)?,
    "create_worktree_session" => crate::worktrees::create(app, parse_input(&params)?).await?,
    "get_workspace_snapshot" => events::workspace_snapshot(state)?,
    "get_session_snapshot" => events::session_snapshot(&app, parse_input(&params)?)?,
    "observe_state" => events::observe(&app, parse_input(&params)?)?,
    "unobserve_state" => events::unobserve(&app, parse_input(&params)?)?,
    "worker_directory" => crate::workers::directory(state)?,
    "worker_threads" => crate::workers::threads(state)?,
    "worker_session" => crate::workers::session(state, parse_input(&params)?)?,
    "worker_open" => crate::workers::open_view_thread(state, parse_input(&params)?)?,
    "worker_send" => crate::workers::send(state, None, parse_input(&params)?)?,
    "worker_set_runtime" => crate::workers::set_runtime(state, parse_input(&params)?)?,
    "worker_get_runtime" => crate::workers::get_runtime(state, parse_input(&params)?)?,
    "capability_runs" => crate::capabilities::runs(state, parse_input(&params)?)?,
    "capability_decide" => crate::capabilities::decide(&app, parse_input(&params)?)?,
    "capability_respond" => crate::capabilities::respond(&app, parse_input(&params)?)?,
    "capability_focus" => crate::capabilities::set_focus(&app, parse_input(&params)?)?,
    "capability_conversation" => crate::capabilities::conversation(state, parse_input(&params)?)?,
    "prompt_list" => crate::prompts::list(state, parse_input(&params)?)?,
    "prompt_get" => crate::prompts::get(state, parse_input(&params)?)?,
    "prompt_save" => crate::prompts::save(state, parse_input(&params)?)?,
    "prompt_delete" => crate::prompts::delete(state, parse_input(&params)?)?,
    "get_task_runtime_status" => serde_json::json!({"isRunning": state.tasks.has_active()?}),
    "list_workspace_tasks" => state.tasks.workspace_tasks()?,
    "workspace_task" => crate::workers::workspace_task(&app, parse_input(&params)?)?,
    "reload_settings" => reload_settings(app, state)?,
    "get_codex_auth_status" => get_codex_auth_status(parse_input(&params)?, state)?,
    "save_codex_auth_settings_content" => save_codex_auth_settings_content(app, parse_input(&params)?, state)?,
    "start_codex_login" => start_codex_login(parse_input(&params)?, state)?,
    "save_harness_config" => save_harness_config_content(app, parse_input(&params)?, state)?,
    "delete_harness_config" => delete_harness_config_content(app, parse_input(&params)?, state)?,
    "check_harnesses_availability" => check_harnesses_availability_cmd(state)?,
    "set_default_harness" => set_default_harness_content(app, parse_input(&params)?, state)?,
    "set_session_runtime" => set_session_runtime_content(app, parse_input(&params)?, state)?,
    "probe_harness" => probe_harness(app, parse_input(&params)?, state).await?,
    "harness_respond_interaction" => harness_respond_interaction(app, parse_input(&params)?, state)?,
    "list_projected_skills" => list_projected_skills(state)?,
    "save_auth_settings_content" => save_auth_settings_content(app, parse_input(&params)?, state)?,
    "delete_auth_settings_content" => delete_auth_settings_content(app, parse_input(&params)?, state)?,
    "get_settings_scopes" => get_settings_scopes(state)?,
    "save_settings_file_content" => save_settings_file_content(app, parse_input(&params)?, state)?,
    "create_workspace_node" => create_workspace_node(app, parse_input(&params)?, state)?,
    "add_project" => add_project(app, parse_input(&params)?, state)?,
    "remove_project" => remove_project(app, parse_input(&params)?, state)?,
    "rename_workspace_node" => rename_workspace_node(app, parse_input(&params)?, state)?,
    "move_workspace_node" => move_workspace_node(app, parse_input(&params)?, state)?,
    "delete_workspace_node" => delete_workspace_node(app, parse_input(&params)?, state)?,
    "open_session" => open_session(app, parse_input(&params)?, state)?,
    "create_agent_app" => create_agent_app(app, parse_input(&params)?, state)?,
    "update_agent_app" => update_agent_app(app, parse_input(&params)?, state)?,
    "delete_agent_app" => delete_agent_app(app, parse_input(&params)?, state)?,
    "bind_session_agent" => bind_session_agent(app, parse_input(&params)?, state)?,
    "list_context_roots" => list_context_roots(state)?,
    "list_plugins" => list_plugins(state)?,
    "install_plugin" => install_plugin(app, parse_input(&params)?, state)?,
    "install_local_dev_plugin" => install_local_dev_plugin(app, parse_input(&params)?, state)?,
    "uninstall_plugin" => uninstall_plugin(app, parse_input(&params)?, state)?,
    "enable_plugin" => enable_plugin(app, parse_input(&params)?, state)?,
    "disable_plugin" => disable_plugin(app, parse_input(&params)?, state)?,
    "save_plugin_settings" => save_plugin_settings(app, parse_input(&params)?, state)?,
    "reload_plugins" => reload_plugins(app, state)?,
    "plugin_media_register" => plugin_media_register(parse_input(&params)?, state)?,
    "plugin_media_source" => plugin_media_source(parse_input(&params)?, state)?,
    "native_plugin_install" => commands::native_plugins::install(app, parse_input(&params)?, state).await?,
    "native_plugin_dispatch" => commands::native_plugins::dispatch(app, parse_input(&params)?, state).await?,
    "plugin_module" => plugin_module(parse_input(&params)?, state)?,
    "plugin_host_rpc" => plugin_host_rpc(app, parse_input(&params)?, state).await?,
    "plugin_rpc_result" => plugin_rpc_result(app, parse_input(&params)?, state)?,
    "run_session_turn" => run_session_turn(app, parse_input(&params)?, state)?,
    "resume_run" => resume_run(app, parse_input(&params)?, state)?,
    "retry_session_turn" => retry_session_turn(app, parse_input(&params)?, state)?,
    "continue_session_turn" => continue_session_turn(app, parse_input(&params)?, state)?,
    "stop_session_turn" => stop_session_turn(app, parse_input(&params)?, state)?,
    "terminal_list" => state.terminals.list()?,
    "terminal_create" => state.terminals.create(app, state, parse_input(&params)?)?,
    "terminal_write" => state.terminals.write(parse_input(&params)?)?,
    "terminal_resize" => state.terminals.resize(parse_input(&params)?)?,
    "terminal_close" => state.terminals.close(&app, parse_input(&params)?)?,
    "terminal_history" => state.terminals.history(parse_input(&params)?)?,
    "terminal_saved_sessions" => crate::terminal_sessions::load(&state.project_root)?,
    "terminal_claude_quota" => state.terminals.claude_quota(&state.project_root, parse_input(&params)?)?,
    "project_list_files" => crate::project_inspect::list_files(state, parse_input(&params)?)?,
    "project_read_file" => crate::project_inspect::read_file(state, parse_input(&params)?)?,
    "project_git_changes" => crate::project_inspect::git_changes(state, parse_input(&params)?)?,
    "board_list" => crate::boards::list(&state.project_root)?,
    "board_get" => crate::boards::get(&state.project_root, parse_input(&params)?)?,
    "board_save" => crate::boards::save(&app, parse_input(&params)?)?,
    "board_propose" => crate::boards::propose(&app, parse_input(&params)?)?,
    "board_delete" => crate::boards::delete(&app, parse_input(&params)?)?,
}

pub(crate) fn parse_input<T: for<'de> Deserialize<'de>>(params: &Value) -> CoreResult<T> {
    let input = params.get("input").unwrap_or(params).clone();
    serde_json::from_value(input)
        .map_err(|error| CoreError::InvalidParams(format!("Invalid command parameters: {error}")))
}

pub(crate) fn to_value<T: Serialize>(value: T) -> Result<Value, String> {
    serde_json::to_value(value)
        .map_err(|error| format!("Failed to serialize command result: {error}"))
}

#[cfg(test)]
mod tests {
    use super::DailyRuntime;
    use crate::settings::default_settings;
    use crate::util::unique_stamp;
    use serde_json::json;

    fn test_runtime() -> DailyRuntime {
        let root = std::env::temp_dir().join(format!("daily-runtime-test-{}", unique_stamp()));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let settings = default_settings(&root).unwrap();
        DailyRuntime::with_settings(root, settings, |_, _| Ok(())).unwrap()
    }

    #[tokio::test]
    async fn invoke_reports_stable_error_codes() {
        let runtime = test_runtime();

        let unknown = runtime
            .invoke("missing_command", json!({}))
            .await
            .unwrap_err();
        assert_eq!(unknown.code(), "unknown_command");

        let invalid = runtime
            .invoke(
                "open_session",
                json!({ "input": { "sessionId": "not a number" } }),
            )
            .await
            .unwrap_err();
        assert_eq!(invalid.code(), "invalid_params");

        let oversized = runtime
            .invoke(
                "plugin_host_rpc",
                json!({ "input": {
                    "pluginId": "builtin.chart",
                    "method": "storage.set",
                    "payload": { "value": "x".repeat(600 * 1024) },
                }}),
            )
            .await
            .unwrap_err();
        assert_eq!(oversized.code(), "payload_too_large");

        let _ = std::fs::remove_dir_all(runtime.project_root());
    }
}
