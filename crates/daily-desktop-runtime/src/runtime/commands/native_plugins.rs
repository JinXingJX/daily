use crate::agent::{AgentStore, AppSnapshot};
#[cfg(feature = "native-plugins")]
use crate::runtime::commands::plugins;
use crate::runtime::context::RuntimeContext;
use serde::Deserialize;
use serde_json::Value;

#[cfg(feature = "native-plugins")]
pub(crate) use crate::plugins::native::start_runner;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NativePluginInput {
    pub plugin_id: String,
    pub event: Value,
}

pub(crate) async fn dispatch(
    app: RuntimeContext,
    input: NativePluginInput,
    state: &AgentStore,
) -> Result<Value, String> {
    #[cfg(feature = "native-plugins")]
    {
        crate::plugins::native::dispatch(app, input.plugin_id, input.event, state).await
    }
    #[cfg(not(feature = "native-plugins"))]
    {
        let _ = (app, input.plugin_id, input.event, state);
        Err("This Daily backend was built without native plugin support.".into())
    }
}

pub(crate) async fn install(
    app: RuntimeContext,
    input: crate::plugins::InstallLocalDevPluginInput,
    state: &AgentStore,
) -> Result<AppSnapshot, String> {
    #[cfg(feature = "native-plugins")]
    {
        crate::plugins::native::validate_install(&input).await?;
        plugins::install_local_dev_plugin(app, input, state)
    }
    #[cfg(not(feature = "native-plugins"))]
    {
        let _ = (app, input, state);
        Err("This Daily backend was built without native plugin support.".into())
    }
}

#[cfg(all(test, feature = "native-plugins"))]
mod tests {
    use crate::DailyRuntime;
    use serde_json::{json, Value};
    use std::fs;

    #[tokio::test]
    async fn native_component_installs_and_dispatches_through_workspace() {
        let runtime = DailyRuntime::test_runtime();
        let package = runtime.project_root().join("native-package");
        fs::create_dir_all(&package).unwrap();
        let manifest = package.join("plugin.json");
        fs::write(
            &manifest,
            include_bytes!("../../../../../examples/native-plugin/.daily-plugin/plugin.json"),
        )
        .unwrap();
        let component = wat::parse_str(include_str!(
            "../../../../../examples/native-plugin/extension.wat"
        ))
        .unwrap();
        fs::write(package.join("extension.wasm"), component).unwrap();
        runtime
            .invoke(
                "native_plugin_install",
                json!({"input": {"manifestPath": manifest}}),
            )
            .await
            .unwrap();
        let request = json!({"input": {
            "pluginId": "example.daily_native",
            "event": { "kind": "open_view", "viewId": "example.main" },
        }});
        let response = runtime
            .invoke("native_plugin_dispatch", request.clone())
            .await
            .unwrap();
        assert_eq!(response["title"], "Native extension example");
        assert!(matches!(response["elements"], Value::Array(_)));
        runtime
            .invoke(
                "disable_plugin",
                json!({"input": {"pluginId": "example.daily_native"}}),
            )
            .await
            .unwrap();
        assert!(runtime
            .invoke("native_plugin_dispatch", request)
            .await
            .is_err());
        let root = runtime.project_root().to_path_buf();
        runtime.shutdown();
        drop(runtime);
        let _ = fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn native_component_can_finish_a_background_task_without_a_view() {
        let runtime = DailyRuntime::test_runtime();
        let package = runtime.project_root().join("native-task-package");
        fs::create_dir_all(&package).unwrap();
        let manifest = package.join("plugin.json");
        fs::write(
            &manifest,
            json!({
                "identifier": "example.native_task",
                "name": "Background example",
                "entry": "extension.wasm",
                "contributes": { "taskKinds": ["example.task"] },
            })
            .to_string(),
        )
        .unwrap();
        let artifact = json!({"viewId": "example.main", "title": "Saved", "target": {"kind": "example", "id": "entry"}});
        let outcome = json!({"status": "completed", "result": {"artifact": artifact}}).to_string();
        let component = include_str!("../../../../../examples/native-plugin/extension.wat")
            .lines()
            .map(|line| {
                if line.contains("(data (i32.const 128)") {
                    format!(
                        r#"    (data (i32.const 128) "{}")"#,
                        outcome.replace('"', r"\22")
                    )
                } else if line.contains("(i32.store (i32.const 8)") {
                    format!(
                        "      (i32.store (i32.const 8) (i32.const {}))",
                        outcome.len()
                    )
                } else {
                    line.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(
            package.join("extension.wasm"),
            wat::parse_str(component).unwrap(),
        )
        .unwrap();
        runtime
            .invoke(
                "native_plugin_install",
                json!({"input": {"manifestPath": manifest}}),
            )
            .await
            .unwrap();
        runtime
            .invoke(
                "plugin_host_rpc",
                json!({"input": {
                    "pluginId": "example.native_task", "method": "tasks.submit", "payload": {
                        "kind": "example.task", "requestKey": "background-1", "input": {},
                    }
                }}),
            )
            .await
            .unwrap();
        let finished = tokio::time::timeout(std::time::Duration::from_secs(12), async {
            loop {
                let list = runtime
                    .invoke("list_workspace_tasks", json!({}))
                    .await
                    .unwrap();
                let task = &list["tasks"][0];
                if task["status"] == "completed" {
                    return task["artifact"].clone();
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(finished, artifact);
        let root = runtime.project_root().to_path_buf();
        runtime.shutdown();
        drop(runtime);
        let _ = fs::remove_dir_all(root);
    }
}
