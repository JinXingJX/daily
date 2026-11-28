//! Export shared SDK/provider wire types from the desktop package explicitly.
//! Dependency test functions are not run by `cargo test -p daily-desktop-runtime`.
use ts_rs::TS;

#[test]
fn export_bindings_agent_types() {
    let config = ts_rs::Config::from_env();
    macro_rules! export {
        ($($ty:ty),+ $(,)?) => { $(<$ty>::export_all(&config).unwrap();)+ };
    }
    export!(
        daily_agent_core::AgentToolSpec,
        daily_agent_core::SubAgentConfig,
        daily_agent_core::AgentToolCallRecord,
        daily_agent_core::AgentToolObservation,
        daily_agent_core::DynamicAgentToolDefinition,
        daily_agent_core::DynamicAgentToolExecution,
        daily_agent_core::model::ModelUsage,
        daily_agent_core::model::ModelStopReason,
        daily_agent_providers::ModelProviderKind,
        daily_agent_providers::codex::CodexAuthStatusView,
        daily_agent_providers::codex::CodexLoginStartView,
        daily_agent_providers::codex::StartCodexLoginInput,
        crate::harness::HarnessKind,
        crate::harness::HarnessPermissionMode,
        crate::harness::HarnessConfig,
        crate::harness::HarnessStatusView,
        crate::harness::HarnessAvailabilityView,
        crate::harness::HarnessInteractionOption,
        crate::harness::HarnessInteractionEvent,
        crate::harness::RespondHarnessInteractionInput,
        crate::harness::SaveHarnessConfigInput,
        crate::harness::DeleteHarnessConfigInput,
        crate::harness::ProbeHarnessInput,
        crate::harness::SetDefaultHarnessInput,
        crate::harness::SetSessionRuntimeInput,
        crate::skills::ProjectedSkillView,
    );
}
