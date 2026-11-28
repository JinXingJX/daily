//! Shared Gemini wire-format helpers used by both the Gemini API and Antigravity adapters.

use crate::{ModelStopReason, ModelUsage};
use serde_json::{json, Value};

/// Strips unsupported JSON Schema keywords and orphan `required` fields for Gemini protobuf schemas.
pub(crate) fn clean_schema(schema: &Value) -> Value {
    let Some(object) = schema.as_object() else {
        return json!({ "type": "object" });
    };
    let mut result = serde_json::Map::new();
    for key in ["type", "description", "enum", "format", "nullable"] {
        if let Some(value) = object.get(key) {
            result.insert(key.into(), value.clone());
        }
    }
    if let Some(properties) = object.get("properties").and_then(Value::as_object) {
        result.insert(
            "properties".into(),
            Value::Object(
                properties
                    .iter()
                    .map(|(key, value)| (key.clone(), clean_schema(value)))
                    .collect(),
            ),
        );
        if let Some(required) = object.get("required").and_then(Value::as_array) {
            result.insert(
                "required".into(),
                json!(required
                    .iter()
                    .filter(|value| {
                        value
                            .as_str()
                            .is_some_and(|key| properties.contains_key(key))
                    })
                    .collect::<Vec<_>>()),
            );
        }
    }
    if let Some(items) = object.get("items") {
        result.insert("items".into(), clean_schema(items));
    }
    if !result.contains_key("type") {
        result.insert("type".into(), json!("object"));
    }
    Value::Object(result)
}

pub(crate) fn extract_usage(response: &Value) -> Option<ModelUsage> {
    let usage = response.get("usageMetadata")?;
    let count = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
    let thoughts = count("thoughtsTokenCount");
    Some(ModelUsage {
        input_tokens: count("promptTokenCount"),
        output_tokens: count("candidatesTokenCount") + thoughts,
        cached_input_tokens: count("cachedContentTokenCount"),
        reasoning_tokens: thoughts,
    })
}

pub(crate) fn stop_reason(finish_reason: Option<&str>, has_tool_calls: bool) -> ModelStopReason {
    match finish_reason {
        _ if has_tool_calls => ModelStopReason::ToolCalls,
        Some("MAX_TOKENS") => ModelStopReason::MaxTokens,
        Some("STOP") | None => ModelStopReason::Complete,
        Some(_) => ModelStopReason::Other,
    }
}

/// Percent-encodes a single URL path segment (RFC 3986 unreserved + `:`, `_`, `-`, `.`, `~`).
pub(crate) fn encode_path_segment(segment: &str) -> String {
    use std::fmt::Write as _;
    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}
