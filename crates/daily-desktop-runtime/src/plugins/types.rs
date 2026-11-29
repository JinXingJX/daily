use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginManifestView {
    pub identifier: String,
    pub name: String,
    pub description: String,
    pub payload_hint: String,
    pub version: String,
    pub author: String,
    pub source: PluginSourceKind,
    /// Plugin entrypoint relative to the manifest directory (e.g. `.wasm` or module path).
    pub entry: Option<String>,
    pub activation: PluginActivation,
    pub installed: bool,
    pub enabled: bool,
    pub built_in: bool,
    pub contributes: PluginContributions,
    pub settings_schema: Value,
    pub settings: Value,
    pub runtime_errors: Vec<String>,
}

/// When the host loads a plugin module and runs its `activate`.
#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum PluginActivation {
    /// When the workspace opens, for plugins with background work.
    Startup,
    /// When one of its views is first opened.
    #[default]
    OnView,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PluginSourceKind {
    BuiltIn,
    Marketplace,
    LocalDev,
}

#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginContributions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_kinds: Option<Vec<String>>,
    pub renderers: Vec<PluginRendererContribution>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<PluginToolContribution>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompts: Option<Vec<PluginPromptContribution>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<PluginSkillContribution>>,
    pub views: Vec<PluginViewContribution>,
}

impl PluginContributions {
    pub fn tools(&self) -> &[PluginToolContribution] {
        self.tools.as_deref().unwrap_or_default()
    }
    pub fn prompts(&self) -> &[PluginPromptContribution] {
        self.prompts.as_deref().unwrap_or_default()
    }
    pub fn skills(&self) -> &[PluginSkillContribution] {
        self.skills.as_deref().unwrap_or_default()
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PluginSkillContribution {
    pub id: String,
    pub name: String,
    pub description: String,
    pub path: String,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PluginToolContribution {
    pub id: String,
    pub title: String,
    pub description: String,
    pub input_schema: Value,
    pub effect: PluginToolEffect,
    #[serde(default)]
    pub target_kind: Option<String>,
    #[serde(default)]
    pub delegatable: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginToolEffect {
    Read,
    Write,
    Proposal,
    Workflow,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginPromptContribution {
    pub id: String,
    pub title: String,
    pub summary: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub body: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginRendererContribution {
    pub id: String,
    pub name: String,
    pub description: String,
    pub payload_hint: String,
    pub legacy_identifier: Option<String>,
}

/// A page the plugin adds to the app rail; the plugin module mounts it by id.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PluginViewContribution {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub icon: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginSnapshot {
    pub installed: Vec<PluginManifestView>,
    pub enabled: Vec<String>,
    pub marketplace: Vec<PluginMarketplaceEntry>,
    pub runtime_errors: Vec<PluginRuntimeError>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginMarketplaceEntry {
    pub plugin: PluginManifestView,
    pub latest_version: String,
    pub installed: bool,
    pub enabled: bool,
    pub repository: String,
    pub tarball_url: String,
    pub sha256: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginRuntimeError {
    pub plugin_id: String,
    pub message: String,
    pub timestamp: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalDevPluginRef {
    pub plugin_id: String,
    pub manifest_path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallPluginInput {
    pub plugin_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginIdInput {
    pub plugin_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavePluginSettingsInput {
    pub plugin_id: String,
    #[serde(default)]
    pub settings: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallLocalDevPluginInput {
    pub manifest_path: String,
}
