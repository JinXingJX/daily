mod auth;
mod harnesses;
#[cfg(test)]
mod tests;

pub use auth::{delete_auth_settings, save_auth_settings, save_codex_auth_settings};
pub use harnesses::{
    apply_probe_to_harness, delete_harness_config, save_harness_config, set_default_harness,
    update_harness_runtime_defaults,
};

use self::auth::{apply_auth_patch, empty_model_config, normalize_model_selection};
use self::harnesses::resolve_default_harness_id;
use crate::agent::{AgentConfig, AgentConfigView};
use crate::fs_utils::sandbox::resolve_sandboxed_path;
use crate::fs_utils::{atomic_write, atomic_write_private, read_limited_utf8, restrict_to_owner};
use crate::harness::{normalize_harnesses, HarnessConfig};
use crate::limits::{APP_PRIVATE_DIR_NAME, CHAT_MAX_ITERATIONS, MAX_OUTPUT_TOKENS};
use crate::model::{ModelAuthConfig, ModelConfig, ModelConfigView};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

static SETTINGS_IO_LOCK: Mutex<()> = Mutex::new(());

const SETTINGS_FILE_NAME: &str = "settings.json";
const LOCAL_SETTINGS_FILE_NAME: &str = "settings.local.json";
const MAX_SETTINGS_FILE_BYTES: usize = 2 * 1024 * 1024;
const USER_SETTINGS_TEMPLATE: &str = include_str!("../../defaults/user-settings.json");
const PRECEDENCE_NOTE: &str = "Precedence: local > project > user. More specific scopes override broader ones. Provider credentials, image proxies, and agent harness commands are read from user and local settings only.";
const PROJECT_AUTH_IGNORED: &str = "Project settings define auth.configs, which are ignored: provider endpoints and keys are only read from user or local settings so a shared repository cannot redirect your credentials.";
const PROJECT_HARNESSES_IGNORED: &str = "Project settings define harnesses, which are ignored: external ACP harness commands are only read from user or local settings so a shared repository cannot run arbitrary binaries.";
const PROJECT_IMAGE_PROXY_IGNORED: &str = "Project settings define image.proxy, which is ignored: image request proxies are only read from user or local settings so a shared repository cannot redirect your traffic.";
const RETIRED_ANTIGRAVITY_LOGIN_WARNING: &str = "Skipped retired 'antigravity_login' provider configuration; use the 'Antigravity (ACP)' harness (agy acp) instead.";
pub const DEFAULT_IMAGE_MODELS: [&str; 2] = ["gpt-image-1", "gpt-image-1-mini"];
pub const DEFAULT_IMAGE_MODEL: &str = DEFAULT_IMAGE_MODELS[0];

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum SettingsScope {
    User,
    Project,
    Local,
}

impl SettingsScope {
    pub fn label(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
            Self::Local => "local",
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase", default)]
pub struct SettingsDocument {
    pub agent: AgentSettingsPatch,
    pub model: ModelSettingsPatch,
    pub auth: AuthSettingsPatch,
    #[serde(default)]
    pub image: ImageSettingsPatch,
    #[serde(default)]
    pub default_harness_id: Option<String>,
    #[serde(default)]
    pub harnesses: Vec<HarnessConfig>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase", default)]
pub struct ImageSettingsPatch {
    pub default_model: Option<String>,
    pub models: Vec<String>,
    pub proxy: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct ImageConfig {
    pub default_model: String,
    pub models: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<String>,
}

impl Default for ImageConfig {
    fn default() -> Self {
        Self {
            default_model: DEFAULT_IMAGE_MODEL.into(),
            models: DEFAULT_IMAGE_MODELS.iter().map(|m| (*m).into()).collect(),
            proxy: None,
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase", default)]
pub struct AgentSettingsPatch {
    pub system_prompt: Option<String>,
    pub max_iterations: Option<u16>,
    pub dialogue_window: Option<u8>,
    pub memory_window: Option<u8>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase", default)]
pub struct ModelSettingsPatch {
    pub model: Option<String>,
    pub temperature: Option<f32>,
    pub max_output_tokens: Option<u32>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase", default)]
pub struct AuthSettingsPatch {
    pub selected_auth_config_id: Option<String>,
    pub configs: Vec<ModelAuthConfig>,
}

#[derive(Clone, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct SettingsView {
    pub precedence_note: String,
    /// Problems found while merging scopes, shown next to the settings editor.
    pub warnings: Vec<String>,
    pub effective: EffectiveSettingsView,
    pub scopes: Vec<SettingsScopeView>,
}

#[derive(Clone, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct EffectiveSettingsView {
    pub agent: AgentConfigView,
    pub model: ModelConfigView,
    pub image: ImageConfig,
    pub default_harness_id: String,
    pub harnesses: Vec<HarnessConfig>,
}

#[derive(Clone, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct SettingsScopeView {
    pub scope: SettingsScope,
    pub path: String,
    pub exists: bool,
    pub editable: bool,
    pub content: String,
    pub document: SettingsDocument,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct SaveSettingsFileInput {
    pub scope: SettingsScope,
    pub content: String,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct SaveCodexAuthSettingsInput {
    pub id: Option<String>,
    pub name: Option<String>,
    pub codex_home: Option<String>,
    pub base_url: Option<String>,
    pub default_model: Option<String>,
    #[serde(default)]
    pub models: Vec<String>,
    pub follow_codex: Option<bool>,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct SaveAuthSettingsInput {
    pub config: ModelAuthConfig,
    /// Also make this configuration the default provider (the default when omitted).
    #[serde(default = "default_select")]
    #[cfg_attr(feature = "ts", ts(optional, as = "Option<bool>"))]
    pub select: bool,
}

fn default_select() -> bool {
    true
}

#[derive(Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct DeleteAuthSettingsInput {
    pub id: String,
}

pub struct LoadedSettings {
    pub agent: AgentConfig,
    pub model: ModelConfig,
    pub view: SettingsView,
}

pub fn default_settings(project_root: &Path) -> Result<LoadedSettings, String> {
    let default_document = default_user_settings_document()?;
    let mut agent = AgentConfig::seeded();
    let mut model = empty_model_config();
    let mut image = ImageConfig::default();
    let mut warnings = Vec::new();
    apply_agent_patch(&mut agent, &default_document.agent);
    apply_model_patch(&mut model, &default_document.model);
    apply_auth_patch(&mut model, &default_document.auth);
    apply_image_patch(
        &mut image,
        &default_document.image,
        SettingsScope::User,
        &mut warnings,
    );
    normalize_model_selection(&mut model);
    let harnesses = normalize_harnesses(default_document.harnesses.clone());
    let default_harness_id =
        resolve_default_harness_id(default_document.default_harness_id.as_deref(), &harnesses);
    let view = SettingsView {
        precedence_note: PRECEDENCE_NOTE.into(),
        warnings,
        effective: EffectiveSettingsView {
            agent: agent.view(),
            model: model.view(),
            image,
            default_harness_id,
            harnesses,
        },
        scopes: [
            SettingsScope::User,
            SettingsScope::Project,
            SettingsScope::Local,
        ]
        .into_iter()
        .map(|scope| {
            Ok(SettingsScopeView {
                scope,
                path: scope_path(project_root, scope)?.display().to_string(),
                exists: false,
                editable: true,
                content: if scope == SettingsScope::User {
                    USER_SETTINGS_TEMPLATE.to_string()
                } else {
                    String::new()
                },
                document: if scope == SettingsScope::User {
                    default_document.clone()
                } else {
                    SettingsDocument::default()
                },
            })
        })
        .collect::<Result<Vec<_>, String>>()?,
    };

    Ok(LoadedSettings { agent, model, view })
}

pub fn load_settings(project_root: &Path) -> Result<LoadedSettings, String> {
    seed_user_settings_if_missing(project_root)?;
    protect_credential_files(project_root);
    let mut warnings = Vec::new();
    let mut scopes = load_scope_documents(project_root, &mut warnings)?;
    let mut agent = AgentConfig::seeded();
    let mut model = empty_model_config();
    let mut image = ImageConfig::default();
    let mut raw_harnesses: Vec<HarnessConfig> = Vec::new();
    let mut raw_default_harness_id: Option<String> = None;

    // Lowest precedence to highest precedence.
    for scope in [
        SettingsScope::User,
        SettingsScope::Project,
        SettingsScope::Local,
    ] {
        if let Some(document) = scopes
            .iter()
            .find(|entry| entry.scope == scope)
            .map(|entry| entry.document.clone())
        {
            apply_agent_patch(&mut agent, &document.agent);
            apply_model_patch(&mut model, &document.model);
            apply_image_patch(&mut image, &document.image, scope, &mut warnings);
            let mut auth = document.auth;
            if scope == SettingsScope::Project && !auth.configs.is_empty() {
                auth.configs.clear();
                warnings.push(PROJECT_AUTH_IGNORED.to_string());
            }
            apply_auth_patch(&mut model, &auth);
            if scope == SettingsScope::Project {
                if !document.harnesses.is_empty() || document.default_harness_id.is_some() {
                    warnings.push(PROJECT_HARNESSES_IGNORED.to_string());
                }
            } else {
                raw_harnesses.extend(document.harnesses);
                if let Some(id) = document
                    .default_harness_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    raw_default_harness_id = Some(id.to_string());
                }
            }
        }
    }
    normalize_model_selection(&mut model);
    let harnesses = normalize_harnesses(raw_harnesses);
    let default_harness_id =
        resolve_default_harness_id(raw_default_harness_id.as_deref(), &harnesses);

    let view = SettingsView {
        precedence_note: PRECEDENCE_NOTE.into(),
        warnings,
        effective: EffectiveSettingsView {
            agent: agent.view(),
            model: model.view(),
            image,
            default_harness_id,
            harnesses,
        },
        scopes: scopes
            .drain(..)
            .map(|entry| SettingsScopeView {
                scope: entry.scope,
                path: entry.path.display().to_string(),
                exists: entry.exists,
                editable: true,
                content: entry.content,
                document: entry.document,
            })
            .collect(),
    };

    Ok(LoadedSettings { agent, model, view })
}

pub fn save_settings_file(
    project_root: &Path,
    input: SaveSettingsFileInput,
) -> Result<LoadedSettings, String> {
    let _guard = SETTINGS_IO_LOCK
        .lock()
        .map_err(|_| "Settings storage is unavailable.".to_string())?;
    let path = scope_path(project_root, input.scope)?;
    if input.content.len() > MAX_SETTINGS_FILE_BYTES {
        return Err(format!(
            "{} settings exceed the {MAX_SETTINGS_FILE_BYTES} byte limit.",
            input.scope.label()
        ));
    }
    let trimmed = input.content.trim();

    if trimmed.is_empty() {
        if input.scope == SettingsScope::User {
            write_user_settings_template(&path)?;
        } else if path.exists() {
            fs::remove_file(&path).map_err(|error| {
                format!(
                    "Failed to remove {} settings at {}: {error}",
                    input.scope.label(),
                    path.display()
                )
            })?;
        }
        return load_settings(project_root);
    }

    serde_json::from_str::<SettingsDocument>(&input.content).map_err(|error| {
        format!(
            "Failed to parse {} settings JSON at {}: {error}",
            input.scope.label(),
            path.display()
        )
    })?;

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            format!(
                "Failed to create settings directory {}: {error}",
                parent.display()
            )
        })?;
    }

    let payload = if input.content.ends_with('\n') {
        input.content
    } else {
        format!("{}\n", input.content)
    };
    write_scope_file(input.scope, &path, payload)
        .map_err(|error| format!("Failed to write settings file {}: {error}", path.display()))?;

    load_settings(project_root)
}

pub(super) fn parse_optional_array<T: serde::de::DeserializeOwned>(
    value: Option<&serde_json::Value>,
    field: &str,
) -> Result<Vec<T>, String> {
    match value {
        None | Some(serde_json::Value::Null) => Ok(Vec::new()),
        Some(raw) => serde_json::from_value(raw.clone())
            .map_err(|error| format!("User settings '{field}' is malformed: {error}")),
    }
}

/// Applies `edit` to the user settings JSON (preserving unknown keys) and reloads.
pub(super) fn edit_user_settings(
    project_root: &Path,
    edit: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>) -> Result<(), String>,
) -> Result<LoadedSettings, String> {
    let _guard = SETTINGS_IO_LOCK
        .lock()
        .map_err(|_| "Settings storage is unavailable.".to_string())?;
    seed_user_settings_if_missing(project_root)?;
    let path = scope_path(project_root, SettingsScope::User)?;
    let raw = read_limited_utf8(&path, MAX_SETTINGS_FILE_BYTES, "user settings")?;
    let mut document: serde_json::Value = serde_json::from_str(&raw).map_err(|error| {
        format!(
            "Failed to parse user settings file {}: {error}",
            path.display()
        )
    })?;
    let root = document
        .as_object_mut()
        .ok_or_else(|| "User settings must be a JSON object.".to_string())?;
    edit(root)?;

    let payload = serde_json::to_string_pretty(&document)
        .map_err(|error| format!("Failed to serialize user settings: {error}"))?;
    if payload.len() > MAX_SETTINGS_FILE_BYTES {
        return Err(format!(
            "User settings exceed the {MAX_SETTINGS_FILE_BYTES} byte limit."
        ));
    }
    atomic_write_private(&path, format!("{payload}\n")).map_err(|error| {
        format!(
            "Failed to write user settings file {}: {error}",
            path.display()
        )
    })?;

    load_settings(project_root)
}

fn apply_agent_patch(config: &mut AgentConfig, patch: &AgentSettingsPatch) {
    if let Some(system_prompt) = patch.system_prompt.as_deref() {
        let value = system_prompt.trim();
        if !value.is_empty() {
            config.system_prompt = value.to_string();
        }
    }
    if let Some(max_iterations) = patch.max_iterations {
        config.max_iterations = max_iterations.clamp(1, CHAT_MAX_ITERATIONS as u16);
    }
    if let Some(dialogue_window) = patch.dialogue_window {
        config.dialogue_window = dialogue_window.clamp(1, 24);
    }
    if let Some(memory_window) = patch.memory_window {
        config.memory_window = memory_window.clamp(1, 48);
    }
}

pub(super) fn apply_model_patch(config: &mut ModelConfig, patch: &ModelSettingsPatch) {
    if let Some(model) = patch.model.as_deref() {
        let value = model.trim();
        if !value.is_empty() {
            config.model = value.to_string();
        }
    }
    if let Some(temperature) = patch.temperature {
        if temperature.is_finite() {
            config.temperature = temperature.clamp(0.0, 2.0);
        }
    }
    if let Some(max_output_tokens) = patch.max_output_tokens {
        config.max_output_tokens = max_output_tokens.clamp(128, MAX_OUTPUT_TOKENS);
    }
}

pub(super) fn apply_image_patch(
    config: &mut ImageConfig,
    patch: &ImageSettingsPatch,
    scope: SettingsScope,
    warnings: &mut Vec<String>,
) {
    let custom_models: Vec<String> = patch
        .models
        .iter()
        .map(|model| model.trim())
        .filter(|model| !model.is_empty())
        .fold(Vec::new(), |mut acc, model| {
            if !acc.iter().any(|existing: &String| existing == model) {
                acc.push(model.to_string());
            }
            acc
        });
    if !custom_models.is_empty() {
        config.models = custom_models;
    }
    if let Some(default_model) = patch
        .default_model
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        config.default_model = default_model.to_string();
    }
    if !config.models.iter().any(|m| m == &config.default_model) {
        config.models.insert(0, config.default_model.clone());
    }
    if let Some(proxy) = patch.proxy.as_deref().map(str::trim) {
        if scope == SettingsScope::Project {
            if !proxy.is_empty() {
                warnings.push(PROJECT_IMAGE_PROXY_IGNORED.to_string());
            }
        } else if proxy.is_empty() {
            config.proxy = None;
        } else {
            match reqwest::Url::parse(proxy) {
                Ok(url) if matches!(url.scheme(), "http" | "https") => {
                    config.proxy = Some(proxy.to_string());
                }
                _ => warnings.push(format!(
                    "Ignored invalid image.proxy '{proxy}': Daily image requests support HTTP and HTTPS proxies only."
                )),
            }
        }
    }
}

/// Drops retired `"antigravity_login"` provider entries from raw settings JSON so existing user
/// configs continue loading cleanly after the HTTP adapter was superseded by `Antigravity (ACP)`.
pub(super) fn strip_retired_antigravity_configs(value: &mut serde_json::Value) -> usize {
    let Some(configs) = value
        .get_mut("auth")
        .and_then(|auth| auth.get_mut("configs"))
        .and_then(serde_json::Value::as_array_mut)
    else {
        return 0;
    };
    let before = configs.len();
    configs.retain(|item| {
        item.get("providerKind").and_then(serde_json::Value::as_str) != Some("antigravity_login")
    });
    before - configs.len()
}

struct ScopeDocumentEntry {
    scope: SettingsScope,
    path: PathBuf,
    exists: bool,
    content: String,
    document: SettingsDocument,
}

fn load_scope_documents(
    project_root: &Path,
    warnings: &mut Vec<String>,
) -> Result<Vec<ScopeDocumentEntry>, String> {
    let mut entries = Vec::with_capacity(3);
    for scope in [
        SettingsScope::User,
        SettingsScope::Project,
        SettingsScope::Local,
    ] {
        let path = scope_path(project_root, scope)?;
        let exists = path.exists();
        let (content, document) = if exists {
            let raw = read_limited_utf8(&path, MAX_SETTINGS_FILE_BYTES, "settings file")?;
            let parsed = serde_json::from_str::<serde_json::Value>(&raw).and_then(|mut value| {
                if strip_retired_antigravity_configs(&mut value) > 0
                    && !warnings
                        .iter()
                        .any(|w| w == RETIRED_ANTIGRAVITY_LOGIN_WARNING)
                {
                    warnings.push(RETIRED_ANTIGRAVITY_LOGIN_WARNING.to_string());
                }
                serde_json::from_value::<SettingsDocument>(value)
            });
            let document = match parsed {
                Ok(document) => document,
                Err(error) => {
                    eprintln!(
                        "Failed to parse settings file {}: {error}. Falling back to the default template for this scope.",
                        path.display()
                    );
                    if scope == SettingsScope::User {
                        default_user_settings_document()?
                    } else {
                        SettingsDocument::default()
                    }
                }
            };
            (raw, document)
        } else {
            (String::new(), SettingsDocument::default())
        };

        entries.push(ScopeDocumentEntry {
            scope,
            path,
            exists,
            content,
            document,
        });
    }

    Ok(entries)
}

fn default_user_settings_document() -> Result<SettingsDocument, String> {
    serde_json::from_str(USER_SETTINGS_TEMPLATE)
        .map_err(|error| format!("Failed to parse embedded user settings template: {error}"))
}

fn seed_user_settings_if_missing(project_root: &Path) -> Result<(), String> {
    let path = scope_path(project_root, SettingsScope::User)?;
    if path.exists() {
        return Ok(());
    }

    write_user_settings_template(&path)
}

fn write_user_settings_template(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            format!(
                "Failed to create user settings directory {}: {error}",
                parent.display()
            )
        })?;
    }

    atomic_write_private(path, USER_SETTINGS_TEMPLATE).map_err(|error| {
        format!(
            "Failed to write default user settings file {}: {error}",
            path.display()
        )
    })
}

/// User and local settings can hold provider keys, so they are private to their owner;
/// project settings are meant to be shared.
fn write_scope_file(scope: SettingsScope, path: &Path, payload: String) -> Result<(), String> {
    match scope {
        SettingsScope::User | SettingsScope::Local => atomic_write_private(path, payload),
        SettingsScope::Project => atomic_write(path, payload),
    }
}

/// Tightens settings files written before they were created private, and the user settings
/// directory. Best effort: a failure here must not keep the app from starting.
fn protect_credential_files(project_root: &Path) {
    for scope in [SettingsScope::User, SettingsScope::Local] {
        if let Ok(path) = scope_path(project_root, scope) {
            restrict_to_owner(&path);
            if scope == SettingsScope::User {
                if let Some(directory) = path.parent() {
                    restrict_to_owner(directory);
                }
            }
        }
    }
}

pub(super) fn scope_path(project_root: &Path, scope: SettingsScope) -> Result<PathBuf, String> {
    match scope {
        SettingsScope::User => Ok(crate::util::user_daily_dir()?.join(SETTINGS_FILE_NAME)),
        SettingsScope::Project => resolve_sandboxed_path(
            project_root,
            &format!("{APP_PRIVATE_DIR_NAME}/{SETTINGS_FILE_NAME}"),
        ),
        SettingsScope::Local => resolve_sandboxed_path(
            project_root,
            &format!("{APP_PRIVATE_DIR_NAME}/{LOCAL_SETTINGS_FILE_NAME}"),
        ),
    }
}
