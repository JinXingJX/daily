//! Turn planning, session profile binding, and `TurnRuntimeInput` assembly shared by
//! new turns, async-tool resumes, and failed-turn continuations.

use crate::agent;
use crate::agent::composition::AgentSpec;
use crate::agent::sdk::AgentToolObservation;
use crate::agent::turn::hooks::HookContext;
use crate::agent::types::{AgentTurn, ChatSessionState};
use crate::agent::{AgentHookConfig, AgentStore, TurnImageInput, TurnRuntimeInput};
use crate::limits::{MAX_TURN_IMAGES, MAX_TURN_TEXT_BYTES};
use crate::model::ModelInlineImage;
use crate::state::AppState;
use serde_json::Value;
use std::path::PathBuf;

/// Everything a background turn needs, captured while the state lock is held.
pub(super) struct TurnPlan {
    pub(super) session_id: u64,
    pub(super) turn_id: u64,
    pub(super) bound_agent: agent::AgentAppConfig,
    pub(super) active_object: Option<crate::capabilities::ObjectRef>,
    pub(super) requested_template: Option<Value>,
    /// The user's request, used for hook prompts.
    pub(super) request_prompt: String,
    /// The prompt sent to the primary agent (before on-start hook context).
    pub(super) drive_prompt: String,
    pub(super) images: Vec<ModelInlineImage>,
    pub(super) runtime_input: TurnRuntimeInput,
    /// `None` when resuming: on-start hooks already ran for this turn.
    pub(super) start_hook: Option<AgentHookConfig>,
    pub(super) finish_hook: AgentHookConfig,
    pub(super) hooks: HookContext,
}

pub(super) fn hook_context(
    store: &AgentStore,
    app_state: &AppState,
    dialogue: Vec<agent::DialogueMessage>,
    memory: Vec<agent::MemoryEntry>,
) -> HookContext {
    HookContext {
        execution: daily_agent_core::RunContext::new_with_store(
            "chat.hooks",
            Default::default(),
            store.agent_checkpoints.clone(),
        ),
        dialogue,
        memory,
        agent_apps: app_state.agent_apps.clone(),
        manifests: app_state.plugins.installed_manifests(),
        base_agent_config: app_state.agent_config.clone(),
        base_model_config: app_state.model_config.clone(),
    }
}

pub(crate) fn apply_session_profile(
    app_state: &AppState,
    session: &ChatSessionState,
    bound_agent: &mut agent::AgentAppConfig,
) {
    let effective_harness_id = session
        .harness_id
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if bound_agent.harness_kind.is_acp() {
                bound_agent.harness_id.clone()
            } else {
                app_state.settings.effective.default_harness_id.clone()
            }
        });
    if let Some(harness) = app_state
        .settings
        .effective
        .harnesses
        .iter()
        .find(|h| h.id == effective_harness_id)
        .cloned()
    {
        let switched = bound_agent.harness_id != harness.id;
        bound_agent.harness_id = harness.id.clone();
        bound_agent.harness_kind = harness.kind;
        if harness.kind.is_acp() {
            if let Some(model) = session.model.as_deref().filter(|m| !m.trim().is_empty()) {
                bound_agent.model = model.to_string();
            } else if switched || bound_agent.model.trim().is_empty() {
                bound_agent.model = harness.default_model.clone();
            }
            if let Some(level) = session
                .thought_level
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                bound_agent.thought_level = Some(level.to_string());
            } else if switched {
                bound_agent.thought_level = harness.default_thought_level.clone();
            }
            if let Some(mode) = session.permission_mode {
                bound_agent.permission_mode = mode;
            } else if switched {
                bound_agent.permission_mode = harness.permission_mode;
            }
        } else {
            if let Some(auth_id) = session
                .auth_config_id
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                bound_agent.auth_config_id = auth_id.to_string();
            }
            if let Some(model) = session.model.as_deref().filter(|m| !m.trim().is_empty()) {
                bound_agent.model = model.to_string();
            }
            if let Some(level) = session
                .thought_level
                .as_deref()
                .filter(|s| !s.trim().is_empty())
            {
                bound_agent.thought_level = Some(level.to_string());
            }
        }
    }
}

/// Canonical `TurnRuntimeInput` assembly shared by fresh router turns and resumed/continued turns.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_turn_runtime_input(
    app_state: &AppState,
    session_id: u64,
    spec: &AgentSpec<'_>,
    hooks: &HookContext,
    workspace_root: Option<PathBuf>,
    history_summary: Option<agent::types::ChatHistorySummary>,
    request_images: Vec<ModelInlineImage>,
    prior_tool_observations: Vec<AgentToolObservation>,
    runtime_checkpoint: Option<String>,
    start_ply: usize,
) -> Result<TurnRuntimeInput, String> {
    let manifests = app_state.plugins.prompt_manifests(&spec.plugin_ids);
    let session_project = app_state.session_project(session_id);
    let session_plugin_id = app_state
        .session(session_id)
        .and_then(|session| session.plugin_id.as_deref());
    let mut runtime_input = TurnRuntimeInput {
        capability_resume: None,
        host_tools: Vec::new(),
        execution: Some(
            hooks
                .execution
                .child("primary", None)
                .map_err(|e| e.to_string())?,
        ),
        runtime_checkpoint,
        agent: spec.agent_config(&app_state.agent_config, &manifests),
        model: spec.model(&app_state.model_config),
        workspace_root,
        dialogue: hooks.dialogue.clone(),
        history_summary,
        memory: hooks.memory.clone(),
        request_images,
        prior_tool_observations,
        dynamic_tools: Vec::new(),
        start_ply,
    };
    append_session_scope_prompt(
        &mut runtime_input.agent.system_prompt,
        session_project,
        runtime_input.workspace_root.as_deref(),
        session_plugin_id,
    );
    Ok(runtime_input)
}

/// The runtime input for continuing `turn` with the agent it ran with.
pub(super) fn continuation_input(
    store: &AgentStore,
    app_state: &AppState,
    session: &ChatSessionState,
    turn: &AgentTurn,
    prior_tool_observations: Vec<AgentToolObservation>,
    start_ply: usize,
) -> Result<
    (
        TurnRuntimeInput,
        agent::AgentAppConfig,
        Vec<ModelInlineImage>,
        HookContext,
    ),
    String,
> {
    let mut agent_app = session
        .worker_binding
        .as_ref()
        .map(|binding| binding.profile.clone())
        .or_else(|| {
            turn.agent_app_id.and_then(|agent_id| {
                app_state
                    .agent_apps
                    .iter()
                    .find(|agent| agent.id == agent_id)
                    .cloned()
            })
        })
        .or_else(|| app_state.find_agent_to_run(session.id, &turn.prompt))
        .ok_or_else(|| "No agent is available to continue this turn.".to_string())?;
    if session.worker_binding.is_none() {
        apply_session_profile(app_state, session, &mut agent_app);
    }
    let spec = AgentSpec::for_chat(&agent_app, session.worker_binding.is_some());
    let request_images = turn
        .images
        .clone()
        .into_iter()
        .map(|image| image.into_model_image())
        .collect::<Result<Vec<_>, String>>()?;
    let hooks = hook_context(
        store,
        app_state,
        session.messages.clone(),
        session.memory.clone(),
    );
    let session_workspace_root = app_state.session_execution_root(session.id)?;
    let runtime_checkpoint = turn
        .checkpoint
        .as_ref()
        .and_then(|c| c.runtime.as_ref())
        .map(|reference| reference.run_id.clone());
    let runtime_input = build_turn_runtime_input(
        app_state,
        session.id,
        &spec,
        &hooks,
        session_workspace_root,
        session.history_summary.clone(),
        request_images.clone(),
        prior_tool_observations,
        runtime_checkpoint,
        start_ply,
    )?;
    Ok((runtime_input, agent_app, request_images, hooks))
}

fn append_session_scope_prompt(
    system_prompt: &mut String,
    project: Option<&agent::LocalProject>,
    directory: Option<&std::path::Path>,
    plugin_id: Option<&str>,
) {
    if let Some(project) = project {
        system_prompt.push_str(&format!(
            "\nActive local project: {} ({}). Workspace file tools (workspace.list, workspace.read, workspace.search) operate inside this project directory.",
            project.name,
            directory
                .unwrap_or_else(|| std::path::Path::new(&project.path))
                .display()
        ));
    }
    if let Some(plugin_id) = plugin_id {
        system_prompt.push_str(&format!(
            "\nThis conversation is scoped to plugin {plugin_id}. Prefer its tools, prompts, and workflows when fulfilling requests."
        ));
    }
}

pub(crate) fn prepare_turn_request(
    text: String,
    images: Vec<TurnImageInput>,
) -> Result<(String, String, Vec<ModelInlineImage>, Vec<TurnImageInput>), String> {
    if text.len() > MAX_TURN_TEXT_BYTES {
        return Err(format!(
            "Message exceeds the {MAX_TURN_TEXT_BYTES} byte limit."
        ));
    }
    if images.len() > MAX_TURN_IMAGES {
        return Err(format!(
            "A turn can include at most {MAX_TURN_IMAGES} images."
        ));
    }
    let stored_images = images.clone();
    let images = images
        .into_iter()
        .map(|image| image.into_model_image())
        .collect::<Result<Vec<_>, String>>()?;

    let prompt = text.trim().to_string();
    if prompt.is_empty() && images.is_empty() {
        return Err("Message or image input is required.".into());
    }

    let prompt = if prompt.is_empty() {
        "Analyze the attached image(s).".to_string()
    } else {
        prompt
    };
    let display_prompt = if images.is_empty() {
        prompt.clone()
    } else {
        let image_labels = images
            .iter()
            .map(|image| {
                image
                    .name
                    .clone()
                    .unwrap_or_else(|| image.mime_type.clone())
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!("{prompt}\n\n[Attached images: {image_labels}]")
    };

    Ok((prompt, display_prompt, images, stored_images))
}

pub(crate) fn retry_prompt_from_turn(prompt: &str) -> String {
    const ATTACHED_IMAGES_SUFFIX: &str = "\n\n[Attached images: ";

    if let Some(index) = prompt.rfind(ATTACHED_IMAGES_SUFFIX) {
        if prompt.ends_with(']') {
            let stripped = prompt[..index].trim_end();
            if !stripped.is_empty() {
                return stripped.to_string();
            }
        }
    }

    prompt.to_string()
}
