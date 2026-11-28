use crate::model::ModelConfig;
pub(crate) use daily_agent_core::compaction::{estimate_tokens, truncate_middle};
use daily_agent_providers::ProviderModel;

pub(crate) async fn summarize(
    http: &reqwest::Client,
    model: &ModelConfig,
    previous: Option<&str>,
    history: &str,
) -> Result<String, String> {
    let provider = ProviderModel::new(http.clone(), model.provider_config());
    daily_agent_core::compaction::summarize(&provider, previous, history).await
}
