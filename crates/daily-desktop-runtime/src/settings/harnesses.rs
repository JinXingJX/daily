//! Agent harness settings CRUD, probe persistence, and runtime default updates.

use super::{edit_user_settings, load_settings, parse_optional_array, LoadedSettings};
use crate::harness::{
    is_builtin_harness_id, normalize_harnesses, DeleteHarnessConfigInput, HarnessConfig,
    HarnessPermissionMode, HarnessStatusView, SaveHarnessConfigInput, DEFAULT_NATIVE_HARNESS_ID,
};
use std::path::Path;

fn upsert_harness_in_root(
    root: &mut serde_json::Map<String, serde_json::Value>,
    config: HarnessConfig,
) -> Result<(), String> {
    let mut list = parse_optional_array::<HarnessConfig>(root.get("harnesses"), "harnesses")?;
    if let Some(slot) = list.iter_mut().find(|existing| existing.id == config.id) {
        *slot = config;
    } else {
        list.push(config);
    }
    let normalized = normalize_harnesses(list);
    root.insert(
        "harnesses".into(),
        serde_json::to_value(normalized).map_err(|error| error.to_string())?,
    );
    Ok(())
}

pub fn save_harness_config(
    project_root: &Path,
    input: SaveHarnessConfigInput,
) -> Result<LoadedSettings, String> {
    let config = input.config.normalized();
    if !crate::util::valid_slug_id(&config.id) {
        return Err(
            "Harness id must be 1-64 ASCII letters, digits, hyphens, or underscores.".into(),
        );
    }
    if config.kind.is_acp() && config.command.trim().is_empty() {
        return Err("An ACP harness requires an executable command.".into());
    }
    edit_user_settings(project_root, |root| upsert_harness_in_root(root, config))
}

pub fn delete_harness_config(
    project_root: &Path,
    input: DeleteHarnessConfigInput,
) -> Result<LoadedSettings, String> {
    if is_builtin_harness_id(&input.id) {
        return Err("Built-in agent harnesses cannot be deleted.".into());
    }
    edit_user_settings(project_root, |root| {
        let mut list = parse_optional_array::<HarnessConfig>(root.get("harnesses"), "harnesses")?;
        let before = list.len();
        list.retain(|item| item.id != input.id);
        if list.len() == before {
            return Err(format!(
                "Harness configuration '{}' was not found.",
                input.id
            ));
        }
        root.insert(
            "harnesses".into(),
            serde_json::to_value(list).map_err(|error| error.to_string())?,
        );
        Ok(())
    })
}

pub fn apply_probe_to_harness(
    project_root: &Path,
    harness_id: &str,
    status: &HarnessStatusView,
) -> Result<Option<LoadedSettings>, String> {
    if !status.available || !status.authenticated {
        return Ok(None);
    }
    let current = load_settings(project_root)?;
    let Some(mut existing) = current
        .view
        .effective
        .harnesses
        .into_iter()
        .find(|h| h.id == harness_id)
    else {
        return Ok(None);
    };
    let next_models = if status.models.is_empty() {
        existing.models.clone()
    } else {
        status.models.clone()
    };
    let next_default_model =
        if !existing.default_model.is_empty() && next_models.contains(&existing.default_model) {
            existing.default_model.clone()
        } else {
            status
                .default_model
                .clone()
                .or_else(|| next_models.first().cloned())
                .unwrap_or_else(|| existing.default_model.clone())
        };
    let next_thought_levels = if status.thought_levels.is_empty() {
        existing.thought_levels.clone()
    } else {
        status.thought_levels.clone()
    };
    let next_default_thought = existing
        .default_thought_level
        .clone()
        .filter(|level| next_thought_levels.is_empty() || next_thought_levels.contains(level))
        .or_else(|| status.default_thought_level.clone())
        .or_else(|| next_thought_levels.first().cloned());

    if existing.models == next_models
        && existing.default_model == next_default_model
        && existing.thought_levels == next_thought_levels
        && existing.default_thought_level == next_default_thought
    {
        return Ok(None);
    }
    existing.models = next_models;
    existing.default_model = next_default_model;
    existing.thought_levels = next_thought_levels;
    existing.default_thought_level = next_default_thought;
    let loaded = save_harness_config(project_root, SaveHarnessConfigInput { config: existing })?;
    Ok(Some(loaded))
}

pub(super) fn resolve_default_harness_id(
    candidate: Option<&str>,
    harnesses: &[HarnessConfig],
) -> String {
    if let Some(id) = candidate.map(str::trim).filter(|s| !s.is_empty()) {
        if harnesses.iter().any(|h| h.id == id) {
            return id.to_string();
        }
    }
    DEFAULT_NATIVE_HARNESS_ID.to_string()
}

pub fn set_default_harness(
    project_root: &Path,
    harness_id: &str,
) -> Result<LoadedSettings, String> {
    let trimmed = harness_id.trim();
    let current = load_settings(project_root)?;
    if !current
        .view
        .effective
        .harnesses
        .iter()
        .any(|h| h.id == trimmed)
    {
        return Err(format!("Harness '{trimmed}' was not found."));
    }
    edit_user_settings(project_root, |root| {
        root.insert(
            "defaultHarnessId".into(),
            serde_json::Value::String(trimmed.to_string()),
        );
        Ok(())
    })
}

pub fn update_harness_runtime_defaults(
    project_root: &Path,
    harness_id: &str,
    auth_config_id: Option<&str>,
    model: Option<&str>,
    thought_level: Option<Option<&str>>,
    permission_mode: Option<HarnessPermissionMode>,
) -> Result<LoadedSettings, String> {
    let trimmed_id = harness_id.trim();
    let current = load_settings(project_root)?;
    let Some(mut harness) = current
        .view
        .effective
        .harnesses
        .into_iter()
        .find(|h| h.id == trimmed_id)
    else {
        return Err(format!("Harness '{trimmed_id}' was not found."));
    };

    if let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) {
        if harness.kind.is_acp() {
            harness.default_model = model.to_string();
            if !harness.models.is_empty() && !harness.models.iter().any(|m| m == model) {
                harness.models.push(model.to_string());
            }
        }
    }
    if let Some(level_opt) = thought_level {
        harness.default_thought_level = level_opt
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
    if let Some(mode) = permission_mode {
        harness.permission_mode = mode;
    }

    let is_native = !harness.kind.is_acp();
    edit_user_settings(project_root, |root| {
        root.insert(
            "defaultHarnessId".into(),
            serde_json::Value::String(harness.id.clone()),
        );
        upsert_harness_in_root(root, harness)?;
        if is_native {
            if let Some(auth_id) = auth_config_id.map(str::trim).filter(|s| !s.is_empty()) {
                let auth = root
                    .entry("auth")
                    .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
                if let Some(auth_obj) = auth.as_object_mut() {
                    auth_obj.insert(
                        "selectedAuthConfigId".into(),
                        serde_json::Value::String(auth_id.to_string()),
                    );
                }
            }
            if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
                let model_obj = root
                    .entry("model")
                    .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
                if let Some(obj) = model_obj.as_object_mut() {
                    obj.insert("model".into(), serde_json::Value::String(m.to_string()));
                }
            }
        }
        Ok(())
    })
}
