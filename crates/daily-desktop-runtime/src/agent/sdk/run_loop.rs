//! Compatibility adapter: desktop configuration is resolved before entering the SDK.
use super::*;
use crate::model::{ModelCompletionRequest, ModelCompletionResponse, ModelError};
use daily_agent_providers::ProviderModel;

struct CustomDesktopAdapter {
    adapter: Arc<dyn ModelAdapter>,
    desktop_config: ModelConfig,
}

#[async_trait::async_trait]
impl daily_agent_providers::ModelAdapter for CustomDesktopAdapter {
    fn kind(&self) -> ModelProviderKind {
        self.adapter.kind()
    }
    fn supports_images(&self) -> bool {
        self.adapter.supports_images()
    }
    fn supports_streaming(&self) -> bool {
        self.adapter.supports_streaming()
    }
    fn retries_internally(&self) -> bool {
        self.adapter.retries_internally()
    }
    async fn complete(
        &self,
        http: &Client,
        _config: &daily_agent_providers::ModelConfig,
        request: &ModelCompletionRequest,
        on_chunk: Option<
            &mut (dyn FnMut(daily_agent_core::model::ModelStreamChunk) -> Result<(), String>
                      + Send),
        >,
    ) -> Result<ModelCompletionResponse, ModelError> {
        self.adapter
            .complete(http, &self.desktop_config, request, on_chunk)
            .await
    }
}

pub(crate) fn build_provider_model(
    http: Client,
    config: ModelConfig,
    custom_adapter: Option<Arc<dyn ModelAdapter>>,
    session_id: Option<u64>,
    turn_id: Option<u64>,
) -> Arc<dyn daily_agent_core::model::Model> {
    let mut provider_config = config.provider_config();
    let model = match custom_adapter {
        Some(adapter) => {
            provider_config.provider_kind = adapter.kind();
            ProviderModel::with_adapter(
                http,
                provider_config,
                Arc::new(CustomDesktopAdapter {
                    adapter,
                    desktop_config: config,
                }),
            )
        }
        None => ProviderModel::new(http, provider_config),
    };
    Arc::new(model.with_request_context(session_id, turn_id))
}

impl AgentTask {
    async fn into_core(
        self,
        http: &Client,
    ) -> Result<(daily_agent_core::AgentTask, Option<AgentTaskOutcome>), AgentError> {
        let model = build_provider_model(
            http.clone(),
            self.model,
            self.model_adapter,
            self.session_id,
            self.turn_id,
        );
        let mut task = daily_agent_core::AgentTask {
            execution: self.execution.unwrap_or_else(|| {
                daily_agent_core::RunContext::new(self.name.clone(), Default::default())
            }),
            bindings: daily_agent_core::Bindings {
                models: self.model_bindings,
                ..Default::default()
            },
            agent_definitions: self.agent_definitions,
            pending_round: None,
            model,
            name: self.name,
            system_prompt: self.system_prompt,
            user_prompt: self.user_prompt,
            final_instructions: self.final_instructions,
            context: self.context,
            conversation: self.conversation,
            prior_tool_observations: self.prior_tool_observations,
            tools: self.tools,
            max_iterations: self.max_iterations,
            start_ply: self.start_ply,
            observation_budget: self.observation_budget,
            max_output_tokens: self.max_output_tokens,
            temperature: self.temperature,
            inline_images: self.inline_images,
            stream: self.stream,
            require_tool_before_final: self.require_tool_before_final,
            continue_on_tool_error: self.continue_on_tool_error,
            sub_agents: self.sub_agents,
            allow_handoff: self.allow_handoff,
            resume_sub_agent: self.resume_sub_agent,
        };
        task.bindings = task.bindings();
        let checkpoint = match self.checkpoint {
            Some(checkpoint) => Some(checkpoint),
            None => match self.checkpoint_ref {
                Some(id) => Some(
                    task.execution
                        .store()
                        .ok_or_else(|| {
                            AgentError::Output("Checkpoint reference requires storage.".into())
                        })?
                        .load(&id)
                        .await?
                        .ok_or_else(|| {
                            AgentError::Output("Run checkpoint was not found.".into())
                        })?,
                ),
                None => match task.execution.store() {
                    Some(store) => store.load(&task.execution.identity.run_id).await?,
                    None => None,
                },
            },
        };
        if let Some(mut checkpoint) = checkpoint {
            let mut action = self.resume_action;
            if let Some(store) = task.execution.store() {
                if let Some(latest) = store.load(&checkpoint.run.run_id).await? {
                    if latest.revision >= checkpoint.revision {
                        checkpoint = latest;
                    }
                }
                let budget = store.load_tree_budget(&checkpoint.run.run_id).await?;
                let context =
                    daily_agent_core::RunContext::new("budget-recovery", Default::default());
                context.absorb_budget(&checkpoint.budget);
                context.absorb_budget(&budget);
                checkpoint.budget = context.budget();
                if matches!(action, daily_agent_core::checkpoint::ResumeAction::Continue) {
                    action = match checkpoint.phase {
                        daily_agent_core::checkpoint::CheckpointPhase::ModelInFlight
                        | daily_agent_core::checkpoint::CheckpointPhase::Delegating => {
                            daily_agent_core::checkpoint::ResumeAction::RetryModel
                        }
                        daily_agent_core::checkpoint::CheckpointPhase::ToolInFlight {
                            replay_safe: true,
                            ..
                        } => daily_agent_core::checkpoint::ResumeAction::RetrySafeTool,
                        _ => action,
                    };
                }
            }
            if matches!(
                checkpoint.phase,
                daily_agent_core::checkpoint::CheckpointPhase::Completed
            ) {
                let (execution, outcome) = checkpoint.completed_result(task.execution.store())?;
                task.execution = execution;
                return Ok((task, Some(outcome)));
            }
            let restored = match task.execution.store() {
                Some(store) => {
                    checkpoint
                        .restore_tree(&task.bindings, action, store)
                        .await?
                }
                None => checkpoint.restore(&task.bindings, action, None)?,
            };
            Ok((restored, None))
        } else {
            Ok((task, None))
        }
    }
    pub async fn prepare(self, http: &Client) -> Result<PreparedTask, AgentError> {
        let provider = self
            .model_adapter
            .as_ref()
            .map(|m| m.kind())
            .unwrap_or(self.model.provider_kind);
        let (task, outcome) = self.into_core(http).await?;
        Ok(PreparedTask {
            task,
            outcome,
            provider,
        })
    }
}

pub struct PreparedTask {
    task: daily_agent_core::AgentTask,
    outcome: Option<AgentTaskOutcome>,
    provider: ModelProviderKind,
}
impl PreparedTask {
    pub fn execution(&self) -> daily_agent_core::RunContext {
        self.task.execution.clone()
    }
    pub async fn run_until_pause<F>(self, mut emit: F) -> Result<AgentTaskRunResult, AgentError>
    where
        F: FnMut(AgentTaskEvent) -> Result<(), String> + Send,
    {
        if let Some(outcome) = self.outcome {
            return Ok(AgentTaskRunResult::Completed(outcome));
        }
        let provider = self.provider;
        daily_agent_core::run_agent_task_until_pause(self.task, |event| {
            emit(AgentTaskEvent::from_core(event, provider))
        })
        .await
    }
}

pub async fn run_agent_task<F>(
    http: &Client,
    task: AgentTask,
    emit: F,
) -> Result<AgentTaskOutcome, AgentError>
where
    F: FnMut(AgentTaskEvent) -> Result<(), String> + Send,
{
    match task.prepare(http).await?.run_until_pause(emit).await? {
        AgentTaskRunResult::Completed(outcome) => Ok(outcome),
        AgentTaskRunResult::Paused(pause) => Err(AgentError::Output(format!(
            "Agent task paused while waiting for async tool {} ({}).",
            pause.tool_name, pause.tool_id
        ))),
    }
}
pub async fn run_agent_task_until_pause<F>(
    http: &Client,
    task: AgentTask,
    emit: F,
) -> Result<AgentTaskRunResult, AgentError>
where
    F: FnMut(AgentTaskEvent) -> Result<(), String> + Send,
{
    task.prepare(http).await?.run_until_pause(emit).await
}

#[cfg(test)]
pub(super) use daily_agent_core::transcript::transcript_messages;
#[cfg(test)]
pub(super) fn build_task_messages(
    task: &AgentTask,
    observations: &[AgentToolObservation],
    force_final: bool,
) -> Vec<ModelMessage> {
    let mut input = daily_agent_core::AgentTask::new(
        task.name.clone(),
        build_provider_model(
            Client::new(),
            task.model.clone(),
            None,
            task.session_id,
            task.turn_id,
        ),
        task.user_prompt.clone(),
    );
    input.system_prompt = task.system_prompt.clone();
    input.final_instructions = task.final_instructions.clone();
    input.context = task.context.clone();
    input.conversation = task.conversation.clone();
    input.inline_images = task.inline_images.clone();
    input.require_tool_before_final = task.require_tool_before_final;
    daily_agent_core::transcript::build_task_messages(&input, observations, force_final)
}
