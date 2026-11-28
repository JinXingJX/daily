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

    pub async fn read_json<T: DeserializeOwned>(&self, path: &str) -> Result<T, String> {
        serde_json::from_str(&self.read_text(path).await?)
            .map_err(|error| format!("{path}: {error}"))
    }

    pub async fn storage(&self, key: &str) -> Result<Value, String> {
        let mut result: Value = self.call("storage.get", json!({"key": key})).await?;
        Ok(result["value"].take())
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
        let acquired: Value = self
            .call(
                "storage.compareAndSwap",
                json!({"key": key, "expected": previous, "value": lease}),
            )
            .await?;
        if acquired["swapped"] != true {
            return Err(busy.to_owned());
        }
        let result = action().await;
        let _ = self
            .call::<Value>(
                "storage.compareAndSwap",
                json!({"key": key, "expected": lease, "remove": true}),
            )
            .await;
        result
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
