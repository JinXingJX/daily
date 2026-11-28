//! Provider / authentication configuration persistence and precedence merging.

use super::{
    edit_user_settings, load_settings, parse_optional_array, AuthSettingsPatch,
    DeleteAuthSettingsInput, LoadedSettings, SaveAuthSettingsInput, SaveCodexAuthSettingsInput,
};
use crate::model::{
    default_codex_models, normalize_codex_model, normalize_provider_model, ModelAuthConfig,
    ModelConfig, ModelProviderKind, DEFAULT_CODEX_AUTH_CONFIG_ID, DEFAULT_CODEX_MODEL,
    DEFAULT_CODEX_URL,
};
use std::path::Path;

pub fn save_codex_auth_settings(
    project_root: &Path,
    input: SaveCodexAuthSettingsInput,
) -> Result<LoadedSettings, String> {
    let existing = load_settings(project_root)?;
    let id = normalize_optional_string(input.id.as_deref(), DEFAULT_CODEX_AUTH_CONFIG_ID);
    let follow_codex = input.follow_codex.unwrap_or_else(|| {
        existing
            .model
            .auth_configs
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.follow_codex)
            .unwrap_or(true)
    });
    save_auth_config(
        project_root,
        ModelAuthConfig {
            id,
            name: normalize_optional_string(input.name.as_deref(), "Codex"),
            provider_kind: ModelProviderKind::CodexLogin,
            base_url: normalize_optional_string(input.base_url.as_deref(), DEFAULT_CODEX_URL),
            codex_home: normalize_optional_path(input.codex_home.as_deref()),
            default_model: normalize_optional_string(
                input.default_model.as_deref(),
                DEFAULT_CODEX_MODEL,
            ),
            models: normalize_model_list(input.models),
            follow_codex,
            api_key: String::new(),
            api_key_env: None,
        },
        true,
    )
}

pub fn save_auth_settings(
    project_root: &Path,
    input: SaveAuthSettingsInput,
) -> Result<LoadedSettings, String> {
    save_auth_config(project_root, input.config, input.select)
}

/// Removes a provider configuration from user settings.
pub fn delete_auth_settings(
    project_root: &Path,
    input: DeleteAuthSettingsInput,
) -> Result<LoadedSettings, String> {
    edit_user_settings(project_root, |root| {
        let auth = root
            .get_mut("auth")
            .and_then(serde_json::Value::as_object_mut)
            .ok_or_else(|| "User settings have no provider configurations.".to_string())?;
        let mut configs = parse_auth_configs_lenient(auth.get("configs"))?;
        let before = configs.len();
        configs.retain(|config| config.id != input.id);
        if configs.len() == before {
            return Err(format!(
                "Provider configuration {} was not found.",
                input.id
            ));
        }
        if configs.is_empty() {
            return Err("At least one provider configuration must remain.".into());
        }
        if auth
            .get("selectedAuthConfigId")
            .and_then(serde_json::Value::as_str)
            == Some(&input.id)
        {
            auth.insert(
                "selectedAuthConfigId".into(),
                serde_json::Value::String(configs[0].id.clone()),
            );
        }
        auth.insert(
            "configs".into(),
            serde_json::to_value(configs).map_err(|error| error.to_string())?,
        );
        Ok(())
    })
}

pub(crate) fn save_auth_config(
    project_root: &Path,
    config: ModelAuthConfig,
    select: bool,
) -> Result<LoadedSettings, String> {
    let config = config.normalized();
    edit_user_settings(project_root, |root| {
        update_auth_document(root, config, select)
    })
}

pub(super) fn update_auth_document(
    root: &mut serde_json::Map<String, serde_json::Value>,
    config: ModelAuthConfig,
    select: bool,
) -> Result<(), String> {
    let existing_configs =
        parse_auth_configs_lenient(root.get("auth").and_then(|auth| auth.get("configs")))?;
    let selected_config_id = config.id.clone();
    let selected_default_model = config.default_model.clone();

    if select {
        let model = root
            .entry("model")
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        let model = model
            .as_object_mut()
            .ok_or_else(|| "User settings model section must be a JSON object.".to_string())?;
        model.insert(
            "model".into(),
            serde_json::Value::String(selected_default_model),
        );
    }

    let auth = root
        .entry("auth")
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    let auth = auth
        .as_object_mut()
        .ok_or_else(|| "User settings auth section must be a JSON object.".to_string())?;

    let mut configs = existing_configs
        .into_iter()
        .map(ModelAuthConfig::normalized)
        .collect::<Vec<_>>();
    if let Some(index) = configs.iter().position(|existing| existing.id == config.id) {
        configs[index] = config;
    } else {
        configs.push(config);
    }
    configs = dedupe_auth_configs(configs);

    if select {
        auth.insert(
            "selectedAuthConfigId".into(),
            serde_json::Value::String(selected_config_id),
        );
    }
    auth.insert(
        "configs".into(),
        serde_json::to_value(configs)
            .map_err(|error| format!("Failed to serialize auth config: {error}"))?,
    );

    Ok(())
}

/// Merges a scope's provider configurations by id: a config replaces the one with the same id
/// from a lower scope and new ids are appended. The scope's selection wins when it names a
/// known config.
pub(super) fn apply_auth_patch(config: &mut ModelConfig, patch: &AuthSettingsPatch) {
    for auth_config in &patch.configs {
        let auth_config = auth_config.clone().normalized();
        match config
            .auth_configs
            .iter()
            .position(|existing| existing.id == auth_config.id)
        {
            Some(index) => config.auth_configs[index] = auth_config,
            None => config.auth_configs.push(auth_config),
        }
    }
    if let Some(selected) = patch
        .selected_auth_config_id
        .as_deref()
        .map(str::trim)
        .filter(|id| config.auth_configs.iter().any(|c| c.id == *id))
    {
        config.auth_config_id = selected.to_string();
    }
}

/// Provider configurations come only from settings files; the Codex default is added back
/// by [`normalize_model_selection`] when no scope defines any.
pub(super) fn empty_model_config() -> ModelConfig {
    let mut config = ModelConfig::seeded();
    config.auth_configs.clear();
    config
}

pub(super) fn normalize_model_selection(config: &mut ModelConfig) {
    config.auth_configs = dedupe_auth_configs(
        config
            .auth_configs
            .clone()
            .into_iter()
            .map(|auth_config| auth_config.normalized().with_codex_catalog())
            .collect(),
    );
    if config.auth_configs.is_empty() {
        config.auth_configs.push(ModelAuthConfig::codex_default());
    }
    if !config
        .auth_configs
        .iter()
        .any(|auth_config| auth_config.id == config.auth_config_id)
    {
        config.auth_config_id = config.auth_configs[0].id.clone();
    }
    let selected = config.selected_auth_config();
    config.apply_auth_config(&selected);
    let model = config.model.trim();
    // Followed catalogs and user-listed API models drop selections no longer in the list.
    let list_is_authoritative = selected.follow_codex
        || (selected.provider_kind.uses_api_key() && !selected.models.is_empty());
    if model.is_empty() || (list_is_authoritative && !selected.models.iter().any(|m| m == model)) {
        config.model = selected.default_model;
    } else {
        config.model = normalize_provider_model(selected.provider_kind, &config.model);
    }
}

fn parse_auth_configs_lenient(
    value: Option<&serde_json::Value>,
) -> Result<Vec<ModelAuthConfig>, String> {
    let Some(raw) = value.filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let mut filtered = raw.clone();
    if let Some(items) = filtered.as_array_mut() {
        items.retain(|item| {
            item.get("providerKind").and_then(serde_json::Value::as_str)
                != Some("antigravity_login")
        });
    }
    parse_optional_array::<ModelAuthConfig>(Some(&filtered), "auth.configs")
}

fn dedupe_auth_configs(configs: Vec<ModelAuthConfig>) -> Vec<ModelAuthConfig> {
    let mut result = Vec::new();
    for config in configs {
        if !result
            .iter()
            .any(|existing: &ModelAuthConfig| existing.id == config.id)
        {
            result.push(config);
        }
    }
    result
}

fn normalize_optional_string(value: Option<&str>, fallback: &str) -> String {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(fallback)
        .to_string()
}

fn normalize_optional_path(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn normalize_model_list(models: Vec<String>) -> Vec<String> {
    let mut result = Vec::new();
    for model in models {
        let model = normalize_codex_model(&model);
        if !result.iter().any(|existing: &String| existing == &model) {
            result.push(model);
        }
    }
    if result.is_empty() {
        result = default_codex_models();
    }
    result
}
