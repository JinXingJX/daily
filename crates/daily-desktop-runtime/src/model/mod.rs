pub use daily_agent_providers::codex;
pub mod types;

use reqwest::Client;

pub use daily_agent_core::model::ModelError;
#[cfg(test)]
pub use daily_agent_core::model::{ModelErrorKind, ModelToolCall};
pub use types::{
    default_codex_models, normalize_codex_model, normalize_provider_model, ModelAuthConfig,
    ModelCompletionRequest, ModelCompletionResponse, ModelConfig, ModelConfigView,
    ModelInlineImage, ModelMessage, ModelMessageRole, ModelProviderKind, ModelStopReason,
    ModelStreamChunk, ModelToolChoice, ModelUsage, DEFAULT_CODEX_AUTH_CONFIG_ID,
    DEFAULT_CODEX_MODEL, DEFAULT_CODEX_URL,
};

/// Runs `request` on the configured provider, retrying transient failures.
pub async fn complete_model(
    http: &Client,
    config: &ModelConfig,
    request: &ModelCompletionRequest,
    on_chunk: Option<&mut (dyn FnMut(ModelStreamChunk) -> Result<(), String> + Send)>,
) -> Result<ModelCompletionResponse, ModelError> {
    daily_agent_providers::complete_model(http, &config.provider_config(), request, on_chunk).await
}

#[cfg(test)]
pub(crate) mod test_support {
    //! A scripted HTTP server for adapter and agent-loop tests.
    use serde_json::Value;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[derive(Clone)]
    pub(crate) struct Reply {
        pub status: u16,
        pub content_type: &'static str,
        pub body: String,
    }

    impl Reply {
        pub(crate) fn json(body: Value) -> Self {
            Self {
                status: 200,
                content_type: "application/json",
                body: body.to_string(),
            }
        }

        pub(crate) fn error(status: u16, body: &str) -> Self {
            Self {
                status,
                content_type: "application/json",
                body: body.to_string(),
            }
        }
    }

    /// One recorded request body.
    #[derive(Clone)]
    pub(crate) struct Recorded {
        pub body: Value,
    }

    /// Serves `replies` in order and records every request.
    pub(crate) async fn scripted_server(
        replies: Vec<Reply>,
    ) -> (String, Arc<Mutex<Vec<Recorded>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let queue = Arc::new(Mutex::new(VecDeque::from(replies)));
        let seen = Arc::clone(&requests);
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let seen = Arc::clone(&seen);
                let queue = Arc::clone(&queue);
                tokio::spawn(async move {
                    let mut buffer = Vec::new();
                    loop {
                        let mut chunk = [0u8; 8192];
                        let Ok(read) = socket.read(&mut chunk).await else {
                            return;
                        };
                        if read == 0 {
                            return;
                        }
                        buffer.extend_from_slice(&chunk[..read]);
                        let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") else {
                            continue;
                        };
                        let head = String::from_utf8_lossy(&buffer[..end]).to_lowercase();
                        let length = head
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length:"))
                            .and_then(|value| value.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if buffer.len() < end + 4 + length {
                            continue;
                        }
                        let body = buffer[end + 4..end + 4 + length].to_vec();
                        buffer.drain(..end + 4 + length);
                        seen.lock().unwrap().push(Recorded {
                            body: serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null),
                        });
                        let reply = queue
                            .lock()
                            .unwrap()
                            .pop_front()
                            .expect("no scripted response left");
                        let response = format!(
                            "HTTP/1.1 {} X\r\ncontent-type: {}\r\ncontent-length: {}\r\n\r\n{}",
                            reply.status,
                            reply.content_type,
                            reply.body.len(),
                            reply.body
                        );
                        if socket.write_all(response.as_bytes()).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        (format!("http://{address}"), requests)
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{scripted_server, Reply};
    use super::*;
    use serde_json::json;

    fn config(base_url: String) -> ModelConfig {
        ModelConfig {
            provider_kind: ModelProviderKind::OpenAiCompatible,
            base_url,
            model: "test".into(),
            api_key: String::new(),
            ..ModelConfig::seeded()
        }
    }

    fn request() -> ModelCompletionRequest {
        ModelCompletionRequest {
            messages: vec![ModelMessage::user("hi")],
            temperature: 0.2,
            max_output_tokens: Some(64),
            tools: Vec::new(),
            tool_choice: ModelToolChoice::Auto,
            session_id: None,
            turn_id: None,
            request_name: None,
        }
    }

    #[tokio::test]
    async fn transient_failures_are_retried_and_permanent_ones_are_not() {
        let ok =
            json!({ "choices": [{ "message": { "content": "hello" }, "finish_reason": "stop" }] });
        let (url, requests) = scripted_server(vec![
            Reply::error(429, "{\"error\":\"slow down\"}"),
            Reply::json(ok),
            Reply::error(401, "{\"error\":\"bad key\"}"),
        ])
        .await;
        let http = Client::builder().no_proxy().build().unwrap();
        let response = complete_model(&http, &config(url.clone()), &request(), None)
            .await
            .unwrap();
        assert_eq!(response.raw_output, "hello");
        assert_eq!(requests.lock().unwrap().len(), 2);

        let error = complete_model(&http, &config(url), &request(), None)
            .await
            .err()
            .unwrap();
        assert_eq!(error.kind, ModelErrorKind::Auth);
        assert_eq!(requests.lock().unwrap().len(), 3);
    }
}
