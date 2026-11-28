use crate::agent::{AgentStore, AppSnapshot};
#[cfg(feature = "native-plugins")]
use crate::runtime::commands::plugins;
use crate::runtime::context::RuntimeContext;
use serde::Deserialize;
use serde_json::Value;

#[cfg(feature = "native-plugins")]
pub(crate) use enabled::start_runner;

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
        enabled::dispatch(app, input, state).await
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
        enabled::validate_install(&input).await?;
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

#[cfg(feature = "native-plugins")]
mod enabled {
    use super::*;
    use crate::fs_utils::sandbox::resolve_sandboxed_path;
    use crate::plugins::{InstallLocalDevPluginInput, PluginIdInput};
    use crate::runtime::commands::plugins::{plugin_host_rpc, PluginHostRpcInput};
    use std::collections::HashSet;
    use std::io::Read;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, OnceLock};
    use std::time::Duration;
    use tokio::sync::Semaphore;
    use wasmtime::{
        component::{Component, Linker},
        Config, Engine, Store, StoreContextMut, StoreLimits, StoreLimitsBuilder,
    };

    const MAX_COMPONENT_BYTES: u64 = 8 * 1024 * 1024;
    const MAX_JSON_BYTES: usize = 128 * 1024;
    const FUEL: u64 = 12_000_000;
    static ENGINE: OnceLock<Result<Engine, String>> = OnceLock::new();
    static CAPACITY: Semaphore = Semaphore::const_new(4);

    struct Host {
        app: RuntimeContext,
        plugin_id: String,
        limits: StoreLimits,
    }

    fn engine() -> Result<&'static Engine, String> {
        ENGINE
            .get_or_init(|| {
                let mut config = Config::new();
                config.wasm_component_model(true);
                config.consume_fuel(true);
                Engine::new(&config).map_err(|error| error.to_string())
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    fn linker() -> Result<Linker<Host>, String> {
        let mut linker = Linker::new(engine()?);
        linker
            .instance("daily:plugin/host-api@0.1.0")
            .map_err(|e| e.to_string())?
            .func_wrap_async(
                "call",
                |host: StoreContextMut<'_, Host>, (method, raw): (String, String)| {
                    Box::new(async move {
                        let response: Result<String, String> = async {
                            if method.len() > 128 || raw.len() > MAX_JSON_BYTES {
                                return Err("Native plugin request is too large.".into());
                            }
                            let payload = serde_json::from_str(&raw)
                                .map_err(|error| format!("Invalid host payload: {error}"))?;
                            let host = host.data();
                            let result = plugin_host_rpc(
                                host.app.clone(),
                                PluginHostRpcInput {
                                    plugin_id: host.plugin_id.clone(),
                                    method,
                                    payload,
                                },
                                &host.app.store,
                            )
                            .await
                            .map_err(|error| error.to_string())?;
                            let response = serde_json::to_string(&result)
                                .map_err(|error| error.to_string())?;
                            if response.len() > MAX_JSON_BYTES {
                                return Err("Native plugin host response is too large.".into());
                            }
                            Ok(response)
                        }
                        .await;
                        Ok((response,))
                    })
                },
            )
            .map_err(|e| e.to_string())?;
        Ok(linker)
    }

    pub(crate) fn start_runner(app: &RuntimeContext) {
        let Ok(mut runner) = app.store.native_plugin_runner.lock() else {
            return;
        };
        if runner.is_some() {
            return;
        }
        let store = Arc::downgrade(&app.store);
        let emit = app.emit_event.clone();
        *runner = Some(tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(2));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut activated = HashSet::new();
            loop {
                tick.tick().await;
                let Some(store) = store.upgrade() else {
                    break;
                };
                let app = RuntimeContext::new(store.clone(), emit.clone());
                let manifests = match store.state.lock() {
                    Ok(state) => state.plugins.installed_manifests(),
                    Err(_) => continue,
                };
                let mut enabled = HashSet::new();
                for manifest in manifests.into_iter().filter(|manifest| {
                    manifest.enabled
                        && manifest
                            .entry
                            .as_ref()
                            .is_some_and(|entry| entry.ends_with(".wasm"))
                }) {
                    let owner = manifest.identifier;
                    let tools: Vec<_> = manifest
                        .contributes
                        .tools()
                        .iter()
                        .map(|tool| tool.id.clone())
                        .collect();
                    let mut kinds = manifest.contributes.task_kinds.unwrap_or_default();
                    if !tools.is_empty() {
                        kinds.push("daily.capability".into());
                    }
                    if kinds.is_empty() {
                        continue;
                    }
                    enabled.insert(owner.clone());
                    if !activated.contains(&owner) {
                        let result = dispatch(
                            app.clone(),
                            NativePluginInput {
                                plugin_id: owner.clone(),
                                event: serde_json::json!({"kind": "activate"}),
                            },
                            &store,
                        )
                        .await;
                        if result.is_err() {
                            continue;
                        }
                        if crate::capabilities::ready(
                            &store,
                            &owner,
                            serde_json::json!({
                                "token": "native-component", "tools": tools,
                            }),
                        )
                        .is_err()
                        {
                            continue;
                        }
                        activated.insert(owner.clone());
                    }
                    if let Ok(claim) = invoke_host(
                        &app,
                        &owner,
                        "tasks.claim",
                        serde_json::json!({"kinds": kinds}),
                    )
                    .await
                    {
                        if !claim.is_null() {
                            finish_claim(&app, &owner, claim).await;
                        }
                    }
                }
                activated.retain(|owner| {
                    if enabled.contains(owner) {
                        true
                    } else {
                        let _ = crate::capabilities::ready(
                            &store,
                            owner,
                            serde_json::json!({
                                "token": "native-component", "tools": [],
                            }),
                        );
                        false
                    }
                });
            }
        }));
    }

    async fn finish_claim(app: &RuntimeContext, owner: &str, claim: Value) {
        let reply = dispatch(
            app.clone(),
            NativePluginInput {
                plugin_id: owner.into(),
                event: serde_json::json!({"kind": "task", "claim": claim}),
            },
            &app.store,
        )
        .await;
        let outcome = match reply {
            Ok(reply)
                if matches!(
                    reply["status"].as_str(),
                    Some("completed" | "failed" | "waiting_input" | "cancelled")
                ) =>
            {
                reply
            }
            Ok(_) => {
                serde_json::json!({"status": "failed", "error": "Native plugin returned an invalid task outcome."})
            }
            Err(error) => serde_json::json!({"status": "failed", "error": error}),
        };
        let _ = invoke_host(
            app,
            owner,
            "tasks.finish",
            serde_json::json!({
                "taskId": claim["task"]["id"], "leaseToken": claim["leaseToken"],
                "status": outcome["status"], "result": outcome["result"], "error": outcome["error"],
            }),
        )
        .await;
    }

    async fn invoke_host(
        app: &RuntimeContext,
        plugin: &str,
        method: &str,
        payload: Value,
    ) -> Result<Value, String> {
        plugin_host_rpc(
            app.clone(),
            PluginHostRpcInput {
                plugin_id: plugin.into(),
                method: method.into(),
                payload,
            },
            &app.store,
        )
        .await
        .map_err(|error| error.to_string())
    }

    async fn compile(path: PathBuf) -> Result<Component, String> {
        tokio::task::spawn_blocking(move || {
            let file = std::fs::File::open(&path)
                .map_err(|error| format!("Could not open plugin component: {error}"))?;
            if !file
                .metadata()
                .map_err(|error| error.to_string())?
                .is_file()
            {
                return Err("Native plugin component must be a regular file.".into());
            }
            let mut bytes = Vec::new();
            file.take(MAX_COMPONENT_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|error| error.to_string())?;
            if bytes.len() as u64 > MAX_COMPONENT_BYTES {
                return Err("Native plugin component exceeds 8 MiB.".into());
            }
            Component::from_binary(engine()?, &bytes)
                .map_err(|error| format!("Invalid Daily plugin component: {error}"))
        })
        .await
        .map_err(|error| error.to_string())?
    }

    pub(super) async fn validate_install(input: &InstallLocalDevPluginInput) -> Result<(), String> {
        if input.dev_url.is_some() {
            return Err("Native plugins are installed from a local package folder.".into());
        }
        let manifest = Path::new(&input.manifest_path);
        if !manifest.is_absolute()
            || manifest.file_name().and_then(|name| name.to_str()) != Some("plugin.json")
        {
            return Err("Select the native plugin's plugin.json file.".into());
        }
        let manifest = manifest.canonicalize().map_err(|error| error.to_string())?;
        let spec = crate::plugins::manifest::read_dev_manifest(&manifest, None)?;
        if spec.contributes.task_kinds.as_ref().is_some_and(|kinds| {
            kinds.len() > 16
                || kinds.iter().any(|kind| {
                    !crate::plugins::manifest::is_valid_contribution_id(kind)
                        || kind.starts_with("daily.")
                })
        }) {
            return Err("Native plugin task kinds must be valid, non-reserved identifiers.".into());
        }
        let entry = spec
            .entry
            .as_deref()
            .filter(|entry| entry.ends_with(".wasm"))
            .ok_or("Native plugin manifest requires a .wasm component entry.")?;
        let root = manifest
            .parent()
            .ok_or("Native plugin manifest has no parent.")?;
        let path = resolve_sandboxed_path(root, entry)?;
        let _permit = CAPACITY
            .acquire()
            .await
            .map_err(|error| error.to_string())?;
        let component = compile(path).await?;
        linker()?
            .instantiate_pre(&component)
            .map_err(|error| error.to_string())?;
        if component.get_export_index(None, "dispatch").is_none() {
            return Err("Native plugin must export Daily plugin API v1 dispatch.".into());
        }
        Ok(())
    }

    pub(super) async fn dispatch(
        app: RuntimeContext,
        input: NativePluginInput,
        state: &AgentStore,
    ) -> Result<Value, String> {
        let source = plugins::plugin_module(
            PluginIdInput {
                plugin_id: input.plugin_id.clone(),
            },
            state,
        )?;
        if !source.entry.ends_with(".wasm") {
            return Err("This plugin needs a native Wasm component.".into());
        }
        let event = serde_json::to_string(&input.event).map_err(|error| error.to_string())?;
        if event.len() > MAX_JSON_BYTES {
            return Err("Native plugin event is too large.".into());
        }
        let path = resolve_sandboxed_path(Path::new(&source.root), &source.entry)?;
        let _permit = CAPACITY
            .acquire()
            .await
            .map_err(|error| error.to_string())?;
        let component = compile(path).await?;
        let limits = StoreLimitsBuilder::new()
            .memory_size(32 * 1024 * 1024)
            .instances(8)
            .memories(4)
            .table_elements(2048)
            .build();
        let mut store = Store::new(
            engine()?,
            Host {
                app,
                plugin_id: input.plugin_id,
                limits,
            },
        );
        store.limiter(|host| &mut host.limits);
        store.set_fuel(FUEL).map_err(|e| e.to_string())?;
        tokio::time::timeout(Duration::from_secs(15), async {
            let instance = linker()?
                .instantiate_async(&mut store, &component)
                .await
                .map_err(|e| e.to_string())?;
            let dispatch = instance
                .get_typed_func::<(String,), (Result<String, String>,)>(&mut store, "dispatch")
                .map_err(|error| format!("Incompatible native plugin contract: {error}"))?;
            let (response,) = dispatch
                .call_async(&mut store, (event,))
                .await
                .map_err(|error| format!("Native plugin failed: {error}"))?;
            let value = response?;
            if value.len() > MAX_JSON_BYTES {
                return Err("Native plugin view data is too large.".into());
            }
            serde_json::from_str(&value)
                .map_err(|error| format!("Invalid native plugin view data: {error}"))
        })
        .await
        .map_err(|_| "Native plugin request timed out.")?
    }
}
