//! Thin desktop bridge onto `daily-agent-core` and `daily-agent-providers`:
//! binds desktop `ModelConfig` to a `ProviderModel` and recovers persisted
//! SQLite checkpoints before delegating directly to `daily_agent_core::run_agent_task_until_pause`.
use crate::model::{ModelConfig, ModelProviderKind};
use daily_agent_core::checkpoint::{CheckpointPhase, ResumeAction};
use daily_agent_core::{
    AgentError, AgentTask, AgentTaskEvent, AgentTaskOutcome, AgentTaskRunResult, RunContext,
};
use daily_agent_providers::ProviderModel;
use reqwest::Client;
use std::sync::Arc;

#[cfg(test)]
#[path = "runner_tests.rs"]
mod tests;

pub(crate) fn provider_model(
    http: Client,
    config: &ModelConfig,
    session_id: Option<u64>,
    turn_id: Option<u64>,
) -> Arc<dyn daily_agent_core::model::Model> {
    Arc::new(
        ProviderModel::new(http, config.provider_config())
            .with_request_context(session_id, turn_id),
    )
}

pub(crate) fn provider_kind_from_identity(
    identity: &str,
    fallback: ModelProviderKind,
) -> ModelProviderKind {
    let label = identity.split('@').next().unwrap_or(identity);
    ModelProviderKind::from_label(label).unwrap_or(fallback)
}

pub(crate) struct PreparedRun {
    task: AgentTask,
    outcome: Option<AgentTaskOutcome>,
}

impl PreparedRun {
    pub(crate) fn execution(&self) -> RunContext {
        self.task.execution.clone()
    }

    pub(crate) async fn run_until_pause<F>(self, emit: F) -> Result<AgentTaskRunResult, AgentError>
    where
        F: FnMut(AgentTaskEvent) -> Result<(), String> + Send,
    {
        if let Some(outcome) = self.outcome {
            return Ok(AgentTaskRunResult::Completed(outcome));
        }
        daily_agent_core::run_agent_task_until_pause(self.task, emit).await
    }
}

/// Restores an interrupted or paused checkpoint into `task` when one exists in
/// `task.execution`'s checkpoint store, then returns a runnable [`PreparedRun`].
pub(crate) async fn prepare_run(
    mut task: AgentTask,
    checkpoint_ref: Option<String>,
    resume_action: ResumeAction,
) -> Result<PreparedRun, AgentError> {
    task.bindings = task.bindings();
    let checkpoint = match checkpoint_ref {
        Some(id) => Some(
            task.execution
                .store()
                .ok_or_else(|| AgentError::Output("Checkpoint reference requires storage.".into()))?
                .load(&id)
                .await?
                .ok_or_else(|| AgentError::Output("Run checkpoint was not found.".into()))?,
        ),
        None => match task.execution.store() {
            Some(store) => store.load(&task.execution.identity.run_id).await?,
            None => None,
        },
    };
    if let Some(mut checkpoint) = checkpoint {
        let mut action = resume_action;
        if let Some(store) = task.execution.store() {
            if let Some(latest) = store.load(&checkpoint.run.run_id).await? {
                if latest.revision >= checkpoint.revision {
                    checkpoint = latest;
                }
            }
            let budget = store.load_tree_budget(&checkpoint.run.run_id).await?;
            let context = RunContext::new("budget-recovery", Default::default());
            context.absorb_budget(&checkpoint.budget);
            context.absorb_budget(&budget);
            checkpoint.budget = context.budget();
            if matches!(action, ResumeAction::Continue) {
                action = match checkpoint.phase {
                    CheckpointPhase::ModelInFlight | CheckpointPhase::Delegating => {
                        ResumeAction::RetryModel
                    }
                    CheckpointPhase::ToolInFlight {
                        replay_safe: true, ..
                    } => ResumeAction::RetrySafeTool,
                    _ => action,
                };
            }
        }
        if matches!(checkpoint.phase, CheckpointPhase::Completed) {
            let (execution, outcome) = checkpoint.completed_result(task.execution.store())?;
            task.execution = execution;
            return Ok(PreparedRun {
                task,
                outcome: Some(outcome),
            });
        }
        let restored = match task.execution.store() {
            Some(store) => {
                checkpoint
                    .restore_tree(&task.bindings, action, store)
                    .await?
            }
            None => checkpoint.restore(&task.bindings, action, None)?,
        };
        Ok(PreparedRun {
            task: restored,
            outcome: None,
        })
    } else {
        Ok(PreparedRun {
            task,
            outcome: None,
        })
    }
}
