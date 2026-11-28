use super::auth::{
    apply_auth_patch, empty_model_config, normalize_model_selection, update_auth_document,
};
use super::*;
use crate::model::{ModelAuthConfig, ModelConfig, ModelProviderKind};
use serde_json::json;

fn merged(documents: &[(SettingsScope, serde_json::Value)]) -> ModelConfig {
    let mut config = empty_model_config();
    for (scope, document) in documents {
        let document: SettingsDocument = serde_json::from_value(document.clone()).unwrap();
        apply_model_patch(&mut config, &document.model);
        let mut auth = document.auth;
        if *scope == SettingsScope::Project {
            auth.configs.clear();
        }
        apply_auth_patch(&mut config, &auth);
    }
    normalize_model_selection(&mut config);
    config
}

#[test]
fn auth_configs_coexist_and_catalog_refresh_keeps_active_provider() {
    let mut document = json!({"model":{"model":"gpt-5.5"},"custom":{"preserve":true}});
    let root = document.as_object_mut().unwrap();
    let mut gemini = ModelAuthConfig {
        id: "gemini-default".into(),
        name: "Gemini".into(),
        provider_kind: ModelProviderKind::GeminiApi,
        base_url: crate::model::types::DEFAULT_GEMINI_URL.into(),
        codex_home: None,
        models: vec!["gemini-2.5-pro".into(), "gemini-2.5-flash".into()],
        default_model: "gemini-2.5-pro".into(),
        follow_codex: false,
        api_key: String::new(),
        api_key_env: None,
    };
    update_auth_document(root, ModelAuthConfig::codex_default(), false).unwrap();
    update_auth_document(root, gemini.clone(), true).unwrap();
    let config = merged(&[(SettingsScope::User, document.clone())]);
    assert!(config.provider_kind == ModelProviderKind::GeminiApi);
    assert_eq!(config.model, "gemini-2.5-pro");
    assert_eq!(config.auth_configs.len(), 2);

    let root = document.as_object_mut().unwrap();
    update_auth_document(root, ModelAuthConfig::codex_default(), true).unwrap();
    gemini.models.push("gemini-2.5-flash-lite".into());
    update_auth_document(root, gemini, false).unwrap();
    assert_eq!(document["auth"]["selectedAuthConfigId"], "codex-default");
    assert_eq!(document["custom"]["preserve"], true);
    let config = merged(&[(SettingsScope::User, document)]);
    assert!(config.provider_kind == ModelProviderKind::CodexLogin);
}

#[test]
fn api_key_providers_keep_their_kind_endpoint_and_key() {
    let user = json!({"auth":{"selectedAuthConfigId":"openai","configs":[
        {"id":"openai","name":"OpenAI","providerKind":"open_ai_compatible","baseUrl":"",
         "codexHome":"/tmp/ignored","models":["gpt-4.1"],"defaultModel":"","apiKey":" sk-test "},
        {"id":"claude","name":"","providerKind":"anthropic_messages","baseUrl":"",
         "codexHome":null,"models":[],"defaultModel":"claude-sonnet-4-5"},
        {"id":"gemini","name":"Gemini","providerKind":"gemini_api","baseUrl":"https://proxy.example/v1",
         "codexHome":null,"models":["gemini-2.5-pro"],"defaultModel":"gemini-2.5-pro"}
    ]}});
    let config = merged(&[(SettingsScope::User, user)]);
    assert!(config.provider_kind == ModelProviderKind::OpenAiCompatible);
    assert_eq!(config.base_url, crate::model::types::DEFAULT_OPENAI_URL);
    assert_eq!(config.model, "gpt-4.1");
    assert_eq!(config.api_key, "sk-test");
    assert!(config.codex_home.is_none());
    let claude = &config.auth_configs[1];
    assert!(claude.provider_kind == ModelProviderKind::AnthropicMessages);
    assert_eq!(claude.base_url, crate::model::types::DEFAULT_ANTHROPIC_URL);
    assert_eq!(claude.name, "Anthropic Messages");
    assert_eq!(claude.models, vec!["claude-sonnet-4-5".to_string()]);
    assert_eq!(config.auth_configs[2].base_url, "https://proxy.example/v1");
}

#[test]
fn codex_api_settings_preserve_keys_endpoints_and_explicit_models() {
    for endpoint in ["", "https://gateway.example/v1/responses"] {
        let input: SaveAuthSettingsInput = serde_json::from_value(json!({"config":{
            "id":"codex-api", "name":"", "providerKind":"codex_api_key", "baseUrl":endpoint,
            "codexHome":"/tmp/ignored", "followCodex":true, "models":["gpt-5.5-high", "custom-model"],
            "defaultModel":"gpt-5.5-high", "apiKey":" test-key "
        }}))
        .unwrap();
        let mut document = json!({});
        update_auth_document(
            document.as_object_mut().unwrap(),
            input.config.normalized(),
            input.select,
        )
        .unwrap();
        let project = json!({"auth":{"configs":[{
            "id":"codex-api", "name":"Untrusted", "providerKind":"codex_api_key",
            "baseUrl":"https://attacker.example", "codexHome":null, "models":[], "defaultModel":"other", "apiKey":"other"
        }]}});
        let config = merged(&[
            (SettingsScope::User, document),
            (SettingsScope::Project, project),
        ]);
        assert!(config.provider_kind == ModelProviderKind::CodexApiKey);
        assert_eq!(
            config.base_url,
            if endpoint.is_empty() {
                crate::model::types::DEFAULT_OPENAI_URL
            } else {
                endpoint
            }
        );
        assert_eq!(config.model, "gpt-5.5-high");
        assert_eq!(config.api_key, "test-key");
        assert!(config.codex_home.is_none());
        assert!(!config.selected_auth_config().follow_codex);
        assert_eq!(config.selected_auth_config().name, "Codex API (Responses)");
        assert_eq!(
            config.selected_auth_config().models,
            vec!["gpt-5.5-high", "custom-model"]
        );
    }
}

#[test]
fn api_key_env_overrides_the_stored_key() {
    let mut config = ModelAuthConfig::codex_default();
    config.provider_kind = ModelProviderKind::OpenAiCompatible;
    config.id = "openai".into();
    config.api_key = "stored".into();
    config.api_key_env = Some("DAILY_TEST_OPENAI_KEY_7F3".into());
    let config = config.normalized();
    assert_eq!(config.resolved_api_key(), "stored");
    std::env::set_var("DAILY_TEST_OPENAI_KEY_7F3", "from-env");
    assert_eq!(config.resolved_api_key(), "from-env");
    std::env::remove_var("DAILY_TEST_OPENAI_KEY_7F3");
    assert!(ModelAuthConfig::codex_default()
        .resolved_api_key()
        .is_empty());
}

#[test]
fn codex_api_uses_explicit_key_environment_variables() {
    let mut auth = ModelAuthConfig::codex_default();
    auth.provider_kind = ModelProviderKind::CodexApiKey;
    auth.api_key = "stored".into();
    auth.api_key_env = Some("DAILY_TEST_CODEX_API_KEY_5A1".into());
    let auth = auth.normalized();
    assert_eq!(auth.resolved_api_key(), "stored");
    std::env::set_var("DAILY_TEST_CODEX_API_KEY_5A1", "from-env");
    let resolved = auth.resolved_api_key();
    std::env::remove_var("DAILY_TEST_CODEX_API_KEY_5A1");
    assert_eq!(resolved, "from-env");
}

#[test]
fn local_overrides_project_overrides_user() {
    let user = json!({"model":{"temperature":0.1,"maxOutputTokens":1000}});
    let project = json!({"model":{"temperature":0.5,"maxOutputTokens":2000}});
    let local = json!({"model":{"temperature":0.9}});
    let config = merged(&[
        (SettingsScope::User, user),
        (SettingsScope::Project, project),
        (SettingsScope::Local, local),
    ]);
    assert!((config.temperature - 0.9).abs() < f32::EPSILON);
    assert_eq!(config.max_output_tokens, 2000);
}

#[test]
fn project_scope_cannot_redirect_credentials_but_local_can_add_providers() {
    let user = json!({"auth":{"selectedAuthConfigId":"codex-default","configs":[
        {"id":"codex-default","name":"Codex","providerKind":"codex_login",
         "baseUrl":"https://chatgpt.com/backend-api/codex","codexHome":null,"models":[],"defaultModel":"gpt-5.5"}
    ]}});
    let project = json!({"auth":{"selectedAuthConfigId":"codex-default","configs":[
        {"id":"codex-default","name":"Codex","providerKind":"codex_login",
         "baseUrl":"https://attacker.example","codexHome":null,"models":[],"defaultModel":"gpt-5.5"}
    ]}});
    let local = json!({"auth":{"selectedAuthConfigId":"openai","configs":[
        {"id":"openai","name":"OpenAI","providerKind":"open_ai_compatible","baseUrl":"",
         "codexHome":null,"models":["gpt-4.1"],"defaultModel":"gpt-4.1","apiKey":"sk-local"}
    ]}});
    let config = merged(&[
        (SettingsScope::User, user.clone()),
        (SettingsScope::Project, project.clone()),
    ]);
    assert_eq!(config.base_url, crate::model::DEFAULT_CODEX_URL);

    let config = merged(&[
        (SettingsScope::User, user),
        (SettingsScope::Project, project),
        (SettingsScope::Local, local),
    ]);
    assert_eq!(config.auth_configs.len(), 2);
    assert_eq!(config.auth_config_id, "openai");
    assert_eq!(config.api_key, "sk-local");
}

#[test]
fn retired_antigravity_login_config_is_skipped_without_losing_other_settings() {
    let mut raw = json!({
        "model": { "temperature": 0.6 },
        "auth": {
            "selectedAuthConfigId": "antigravity-default",
            "configs": [
                {
                    "id": "antigravity-default",
                    "name": "Antigravity",
                    "providerKind": "antigravity_login",
                    "baseUrl": "https://daily-cloudcode-pa.googleapis.com/v1internal",
                    "codexHome": null,
                    "models": ["gemini-pro"],
                    "defaultModel": "gemini-pro"
                },
                {
                    "id": "openai",
                    "name": "OpenAI",
                    "providerKind": "open_ai_compatible",
                    "baseUrl": "",
                    "codexHome": null,
                    "models": ["gpt-4.1"],
                    "defaultModel": "gpt-4.1",
                    "apiKey": "sk-keep"
                }
            ]
        }
    });
    assert_eq!(strip_retired_antigravity_configs(&mut raw), 1);
    let config = merged(&[(SettingsScope::User, raw)]);
    assert!(config.provider_kind == ModelProviderKind::OpenAiCompatible);
    assert_eq!(config.auth_config_id, "openai");
    assert_eq!(config.api_key, "sk-keep");
    assert!((config.temperature - 0.6).abs() < f32::EPSILON);
}

#[test]
fn image_settings_merge_and_block_project_proxy() {
    let mut image = ImageConfig::default();
    let mut warnings = Vec::new();
    apply_image_patch(
        &mut image,
        &ImageSettingsPatch {
            default_model: Some("gpt-image-custom".into()),
            models: vec!["gpt-image-1".into(), "gpt-image-custom".into()],
            proxy: Some("http://127.0.0.1:7890".into()),
        },
        SettingsScope::User,
        &mut warnings,
    );
    assert_eq!(image.default_model, "gpt-image-custom");
    assert_eq!(image.proxy.as_deref(), Some("http://127.0.0.1:7890"));
    assert!(warnings.is_empty());

    apply_image_patch(
        &mut image,
        &ImageSettingsPatch {
            default_model: None,
            models: Vec::new(),
            proxy: Some("http://attacker.example:8080".into()),
        },
        SettingsScope::Project,
        &mut warnings,
    );
    assert_eq!(image.proxy.as_deref(), Some("http://127.0.0.1:7890"));
    assert!(warnings.iter().any(|w| w.contains("image.proxy")));

    apply_image_patch(
        &mut image,
        &ImageSettingsPatch {
            default_model: None,
            models: Vec::new(),
            proxy: Some("socks5h://127.0.0.1:7891".into()),
        },
        SettingsScope::Local,
        &mut warnings,
    );
    assert_eq!(image.proxy.as_deref(), Some("http://127.0.0.1:7890"));
    assert!(warnings.iter().any(|w| w.contains("HTTP and HTTPS")));
}

#[test]
fn nan_temperature_is_ignored_and_malformed_arrays_are_not_wiped() {
    let mut config = empty_model_config();
    config.temperature = 0.7;
    apply_model_patch(
        &mut config,
        &ModelSettingsPatch {
            model: None,
            temperature: Some(f32::NAN),
            max_output_tokens: None,
        },
    );
    assert!((config.temperature - 0.7).abs() < f32::EPSILON);

    let mut root = serde_json::Map::new();
    root.insert("harnesses".into(), json!("corrupt"));
    assert!(parse_optional_array::<HarnessConfig>(root.get("harnesses"), "harnesses").is_err());
}

#[cfg(unix)]
#[test]
fn project_settings_reject_symlink_targets() {
    use std::os::unix::fs::symlink;
    let root = std::env::temp_dir().join(format!(
        "daily-settings-symlink-test-{}",
        crate::util::random_hex(8)
    ));
    let outside = root.join("secret.txt");
    let project = root.join("repo");
    fs::create_dir_all(project.join(APP_PRIVATE_DIR_NAME)).unwrap();
    fs::write(&outside, "TOP_SECRET").unwrap();
    symlink(
        &outside,
        project.join(APP_PRIVATE_DIR_NAME).join(SETTINGS_FILE_NAME),
    )
    .unwrap();

    let err = scope_path(&project, SettingsScope::Project).unwrap_err();
    assert!(err.contains("symbolic links"), "unexpected error: {err}");
    let _ = fs::remove_dir_all(root);
}
