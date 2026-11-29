//! Native WebAssembly Component Model extension engine, linker, compiled-component cache,
//! and background task runner (`daily:plugin/host-api@0.1.0`).

use crate::agent::AgentStore;
use crate::fs_utils::sandbox::resolve_sandboxed_path;
use crate::plugins::InstallLocalDevPluginInput;
use crate::runtime::commands::plugins::{self, plugin_host_rpc, PluginHostRpcInput};
use crate::runtime::context::RuntimeContext;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};
use tokio::sync::Semaphore;
use wasmtime::{
    component::{Component, Linker},
    Config, Engine, Store, StoreContextMut, StoreLimits, StoreLimitsBuilder,
};

const MAX_COMPONENT_BYTES: u64 = 8 * 1024 * 1024;
const MAX_JSON_BYTES: usize = 128 * 1024;
const MAX_CACHED_COMPONENTS: usize = 16;
const FUEL: u64 = 12_000_000;

pub(crate) const WIT_HOST_INTERFACE: &str = "daily:plugin/host-api@0.1.0";
pub(crate) const WIT_EXPORT_DISPATCH: &str = "dispatch";

struct CachedComponent {
    modified_nanos: u128,
    file_len: u64,
    component: Component,
}

static ENGINE: OnceLock<Result<Engine, String>> = OnceLock::new();
static COMPONENT_CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedComponent>>> = OnceLock::new();
static CAPACITY: Semaphore = Semaphore::const_new(4);
static WORKBENCH_CAPACITY: Semaphore = Semaphore::const_new(4);
const WORKBENCH_READY_TOKEN: &str = "builtin-workbench";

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
        .instance(WIT_HOST_INTERFACE)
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
                        let response =
                            serde_json::to_string(&result).map_err(|error| error.to_string())?;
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
    // Synchronously mark enabled built-in workbenches ready before any command executes
    // so immediate capability / worker calls never hit a startup race.
    register_enabled_workbenches(&app.store);

    let store = Arc::downgrade(&app.store);
    let task_notify = app.store.tasks.notify_handle();
    let emit = app.emit_event.clone();
    *runner = Some(tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut activated_wasm = HashSet::new();
        let mut activated_workbenches = HashSet::new();
        loop {
            let Some(store) = store.upgrade() else {
                break;
            };
            let app = RuntimeContext::new(store.clone(), emit.clone());
            let manifests = store
                .state
                .lock()
                .ok()
                .map(|state| state.plugins.installed_manifests());
            let Some(manifests) = manifests else {
                drop(app);
                drop(store);
                tokio::select! {
                    _ = tick.tick() => {}
                    _ = task_notify.notified() => {}
                }
                continue;
            };
            let mut enabled_wasm = HashSet::new();
            let mut enabled_workbenches = HashSet::new();
            for manifest in manifests.into_iter().filter(|manifest| manifest.enabled) {
                let owner = manifest.identifier;
                if crate::plugins::workbenches::is_native_workbench(&owner) {
                    let tools: Vec<_> = manifest
                        .contributes
                        .tools()
                        .iter()
                        .map(|tool| tool.id.clone())
                        .collect();
                    let kinds = crate::plugins::workbenches::task_kinds(&owner);
                    if kinds.is_empty() {
                        continue;
                    }
                    enabled_workbenches.insert(owner.clone());
                    if !activated_workbenches.contains(&owner)
                        && crate::capabilities::ready(
                            &store,
                            &owner,
                            serde_json::json!({
                                "token": WORKBENCH_READY_TOKEN,
                                "tools": tools,
                            }),
                        )
                        .is_ok()
                    {
                        activated_workbenches.insert(owner.clone());
                    }
                    // Drain available queued tasks up to workbench concurrency capacity.
                    while let Ok(permit) = WORKBENCH_CAPACITY.try_acquire() {
                        match invoke_host(
                            &app,
                            &owner,
                            "tasks.claim",
                            serde_json::json!({"kinds": kinds}),
                        )
                        .await
                        {
                            Ok(claim) if !claim.is_null() => {
                                let app = app.clone();
                                let owner = owner.clone();
                                tokio::spawn(async move {
                                    let _permit = permit;
                                    finish_workbench_claim(app, owner, claim).await;
                                });
                            }
                            _ => break,
                        }
                    }
                    continue;
                }

                if !manifest
                    .entry
                    .as_ref()
                    .is_some_and(|entry| entry.ends_with(".wasm"))
                {
                    continue;
                }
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
                enabled_wasm.insert(owner.clone());
                if !activated_wasm.contains(&owner) {
                    let result = dispatch(
                        app.clone(),
                        owner.clone(),
                        serde_json::json!({"kind": "activate"}),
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
                    activated_wasm.insert(owner.clone());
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
            activated_wasm.retain(|owner| {
                if enabled_wasm.contains(owner) {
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
            activated_workbenches.retain(|owner| {
                if enabled_workbenches.contains(owner) {
                    true
                } else {
                    let _ = crate::capabilities::ready(
                        &store,
                        owner,
                        serde_json::json!({
                            "token": WORKBENCH_READY_TOKEN, "tools": [],
                        }),
                    );
                    false
                }
            });
            drop(app);
            drop(store);
            tokio::select! {
                _ = tick.tick() => {}
                _ = task_notify.notified() => {}
            }
        }
    }));
}

fn register_enabled_workbenches(store: &AgentStore) {
    let manifests = match store.state.lock() {
        Ok(state) => state.plugins.installed_manifests(),
        Err(_) => return,
    };
    for manifest in manifests.into_iter().filter(|manifest| {
        manifest.enabled && crate::plugins::workbenches::is_native_workbench(&manifest.identifier)
    }) {
        let tools: Vec<_> = manifest
            .contributes
            .tools()
            .iter()
            .map(|tool| tool.id.clone())
            .collect();
        let _ = crate::capabilities::ready(
            store,
            &manifest.identifier,
            serde_json::json!({
                "token": WORKBENCH_READY_TOKEN,
                "tools": tools,
            }),
        );
    }
}

async fn finish_workbench_claim(app: RuntimeContext, owner: String, claim: Value) {
    let task_id = claim["task"]["id"].clone();
    let lease_token = claim["leaseToken"].clone();
    let hb_app = app.clone();
    let hb_owner = owner.clone();
    let hb_task_id = task_id.clone();
    let hb_lease_token = lease_token.clone();
    let heartbeat = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(10));
        interval.tick().await;
        loop {
            interval.tick().await;
            let _ = invoke_host(
                &hb_app,
                &hb_owner,
                "tasks.heartbeat",
                serde_json::json!({
                    "taskId": hb_task_id,
                    "leaseToken": hb_lease_token,
                }),
            )
            .await;
        }
    });

    let reply = crate::plugins::workbenches::execute_claim(app.clone(), owner.clone(), claim).await;
    heartbeat.abort();

    let outcome = match reply {
        Ok(reply)
            if matches!(
                reply["status"].as_str(),
                Some("completed" | "failed" | "waiting_input" | "cancelled")
            ) =>
        {
            reply
        }
        Ok(result) => serde_json::json!({ "status": "completed", "result": result }),
        Err(error) => serde_json::json!({ "status": "failed", "error": error }),
    };
    let _ = invoke_host(
        &app,
        &owner,
        "tasks.finish",
        serde_json::json!({
            "taskId": task_id,
            "leaseToken": lease_token,
            "status": outcome["status"],
            "result": outcome["result"],
            "error": outcome["error"],
        }),
    )
    .await;
}

async fn finish_claim(app: &RuntimeContext, owner: &str, claim: Value) {
    let reply = dispatch(
        app.clone(),
        owner.into(),
        serde_json::json!({"kind": "task", "claim": claim}),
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
    Box::pin(plugin_host_rpc(
        app.clone(),
        PluginHostRpcInput {
            plugin_id: plugin.into(),
            method: method.into(),
            payload,
        },
        &app.store,
    ))
    .await
    .map_err(|error| error.to_string())
}

async fn compile(path: PathBuf) -> Result<Component, String> {
    tokio::task::spawn_blocking(move || {
        let file = std::fs::File::open(&path)
            .map_err(|error| format!("Could not open plugin component: {error}"))?;
        let metadata = file.metadata().map_err(|error| error.to_string())?;
        if !metadata.is_file() {
            return Err("Native plugin component must be a regular file.".into());
        }
        let modified_nanos = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        let file_len = metadata.len();
        if let Ok(cache) = COMPONENT_CACHE
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
        {
            if let Some(entry) = cache.get(&path) {
                if entry.modified_nanos == modified_nanos && entry.file_len == file_len {
                    return Ok(entry.component.clone());
                }
            }
        }
        let mut bytes = Vec::new();
        file.take(MAX_COMPONENT_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        if bytes.len() as u64 > MAX_COMPONENT_BYTES {
            return Err("Native plugin component exceeds 8 MiB.".into());
        }
        let component = Component::from_binary(engine()?, &bytes)
            .map_err(|error| format!("Invalid Daily plugin component: {error}"))?;
        if let Ok(mut cache) = COMPONENT_CACHE
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
        {
            if cache.len() >= MAX_CACHED_COMPONENTS && !cache.contains_key(&path) {
                cache.clear();
            }
            cache.insert(
                path,
                CachedComponent {
                    modified_nanos,
                    file_len,
                    component: component.clone(),
                },
            );
        }
        Ok(component)
    })
    .await
    .map_err(|error| error.to_string())?
}

pub(crate) async fn validate_install(input: &InstallLocalDevPluginInput) -> Result<(), String> {
    let manifest = Path::new(&input.manifest_path);
    if !manifest.is_absolute()
        || manifest.file_name().and_then(|name| name.to_str()) != Some("plugin.json")
    {
        return Err("Select the native plugin's plugin.json file.".into());
    }
    let manifest = manifest.canonicalize().map_err(|error| error.to_string())?;
    let spec = crate::plugins::manifest::read_dev_manifest(&manifest)?;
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
    if component
        .get_export_index(None, WIT_EXPORT_DISPATCH)
        .is_none()
    {
        return Err("Native plugin must export Daily plugin API v1 dispatch.".into());
    }
    Ok(())
}

pub(crate) async fn dispatch(
    app: RuntimeContext,
    plugin_id: String,
    event: Value,
    state: &AgentStore,
) -> Result<Value, String> {
    let (root, entry) = plugins::resolve_plugin_entry(&plugin_id, state)?;
    if !entry.ends_with(".wasm") {
        return Err("This plugin needs a native Wasm component.".into());
    }
    let event = serde_json::to_string(&event).map_err(|error| error.to_string())?;
    if event.len() > MAX_JSON_BYTES {
        return Err("Native plugin event is too large.".into());
    }
    let path = resolve_sandboxed_path(&root, &entry)?;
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
            plugin_id,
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
            .get_typed_func::<(String,), (Result<String, String>,)>(&mut store, WIT_EXPORT_DISPATCH)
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
