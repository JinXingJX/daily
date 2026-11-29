use crate::sidecar::Sidecar;
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};

#[derive(Clone)]
pub struct PluginHost {
    client: Sidecar,
    pub id: &'static str,
}

#[derive(Deserialize)]
pub struct Directory {
    pub entries: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub name: String,
    pub is_directory: bool,
}

#[derive(Deserialize)]
struct TextFile {
    content: String,
}

impl PluginHost {
    pub fn new(client: Sidecar, id: &'static str) -> Self {
        Self { client, id }
    }

    pub async fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        payload: Value,
    ) -> Result<T, String> {
        self.client
            .call(
                "plugin_host_rpc",
                json!({
                    "input": { "pluginId": self.id, "method": method, "payload": payload },
                }),
            )
            .await
    }

    pub async fn directory(&self, path: &str) -> Result<Directory, String> {
        self.call("plugin.files.list", json!({ "path": path }))
            .await
    }

    pub async fn read_text(&self, path: &str) -> Result<String, String> {
        let file: TextFile = self
            .call("plugin.files.readText", json!({ "path": path }))
            .await?;
        Ok(file.content)
    }

    pub async fn read_optional_text(&self, path: &str) -> Result<Option<String>, String> {
        #[derive(Deserialize)]
        struct OptionalTextFile {
            content: Option<String>,
        }
        let file: OptionalTextFile = self
            .call(
                "plugin.files.readText",
                json!({ "path": path, "allowMissing": true }),
            )
            .await?;
        Ok(file.content)
    }

    pub async fn write_text(&self, path: &str, content: &str) -> Result<(), String> {
        self.call::<Value>(
            "plugin.files.writeText",
            json!({ "path": path, "content": content }),
        )
        .await?;
        Ok(())
    }

    pub async fn remove_file(&self, path: &str) -> Result<(), String> {
        self.call::<Value>("plugin.files.remove", json!({ "path": path }))
            .await?;
        Ok(())
    }

    pub async fn read_json<T: DeserializeOwned>(&self, path: &str) -> Result<T, String> {
        serde_json::from_str(&self.read_text(path).await?)
            .map_err(|error| format!("{path}: {error}"))
    }

    pub async fn storage(&self, key: &str) -> Result<Value, String> {
        let mut result: Value = self.call("storage.get", json!({"key": key})).await?;
        Ok(result["value"].take())
    }

    pub async fn set_storage(&self, key: &str, value: &Value) -> Result<(), String> {
        self.call::<Value>("storage.set", json!({ "key": key, "value": value }))
            .await?;
        Ok(())
    }

    pub async fn list_storage(&self) -> Result<serde_json::Map<String, Value>, String> {
        self.call("storage.list", json!({})).await
    }

    pub async fn compare_and_swap(
        &self,
        key: &str,
        expected: Value,
        value: Option<Value>,
    ) -> Result<bool, String> {
        let payload = match value {
            Some(value) => json!({"key": key, "expected": expected, "value": value}),
            None => json!({"key": key, "expected": expected, "remove": true}),
        };
        let result: Value = self.call("storage.compareAndSwap", payload).await?;
        Ok(result["swapped"] == true)
    }

    pub async fn with_lease<T>(
        &self,
        key: &str,
        duration_ms: i64,
        busy: &str,
        action: impl AsyncFnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let previous = self.storage(key).await?;
        let now = chrono::Utc::now().timestamp_millis();
        if previous["expiresAt"]
            .as_i64()
            .is_some_and(|expires| expires > now)
        {
            return Err(busy.to_owned());
        }
        let lease =
            json!({"owner": uuid::Uuid::new_v4().to_string(), "expiresAt": now + duration_ms});
        if !self
            .compare_and_swap(key, previous, Some(lease.clone()))
            .await?
        {
            return Err(busy.to_owned());
        }
        let result = action().await;
        let _ = self.compare_and_swap(key, lease, None).await;
        result
    }

    /// Submits a durable plugin task and awaits its terminal snapshot.
    pub async fn run_task(
        &self,
        kind: &str,
        title: &str,
        scope: &str,
        exclusive_key: Option<&str>,
        input: Value,
    ) -> Result<Value, String> {
        let mut payload = json!({
            "kind": kind,
            "title": title,
            "scope": scope,
            "requestKey": uuid::Uuid::new_v4().to_string(),
            "input": input,
        });
        if let Some(key) = exclusive_key {
            payload["exclusiveKey"] = json!(key);
        }
        let submitted: Value = self.call("tasks.submit", payload).await?;
        let task_id = submitted["id"]
            .as_str()
            .ok_or("任务提交未返回有效 ID。")?
            .to_owned();
        for _ in 0..2000 {
            let task: Value = self.call("tasks.get", json!({ "taskId": task_id })).await?;
            match task["status"].as_str() {
                Some("completed") => return Ok(task["result"].clone()),
                Some("failed" | "cancelled" | "interrupted") => {
                    return Err(task["error"]
                        .as_str()
                        .unwrap_or("后台 AI 任务未能完成，请在任务收件箱中查看或重试。")
                        .to_owned());
                }
                Some("waiting_input") => return Ok(task),
                _ => tokio::time::sleep(std::time::Duration::from_millis(300)).await,
            }
        }
        Err("后台任务仍在运行，请在任务收件箱中查看进度。".into())
    }
}

pub fn valid_component(id: &str) -> bool {
    !id.is_empty()
        && id.encode_utf16().count() <= 128
        && id != "."
        && id != ".."
        && !id.contains(['/', '\\', ':'])
        && !id.chars().any(char::is_control)
}
