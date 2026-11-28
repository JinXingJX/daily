//! Minimal newline-delimited JSON-RPC stdio <-> Streamable HTTP MCP bridge.

use super::tools::jsonrpc_error;
use serde_json::Value;
use tokio::io::{AsyncWriteExt, BufReader};

const MAX_STDIO_LINE_BYTES: usize = 16 * 1024 * 1024;

/// Runs a minimal newline-delimited JSON-RPC stdio <-> Streamable HTTP MCP bridge.
/// Used as a fallback when an external ACP server only supports `stdio` MCP servers.
pub async fn run_mcp_stdio_bridge(url: &str, token: &str) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .map_err(|error| format!("Failed to initialize MCP bridge HTTP client: {error}"))?;

    let mut reader = BufReader::new(tokio::io::stdin());
    let mut stdout = tokio::io::stdout();
    let mut line = Vec::new();

    loop {
        line.clear();
        let read = crate::util::read_bounded_line(
            &mut reader,
            &mut line,
            MAX_STDIO_LINE_BYTES,
            "MCP stdio frame exceeds size limit",
        )
        .await
        .map_err(|error| format!("MCP stdio read failed: {error}"))?;
        if read == 0 {
            break;
        }
        let trimmed = std::str::from_utf8(&line)
            .map_err(|error| format!("MCP stdio UTF-8 error: {error}"))?
            .trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed_id = serde_json::from_str::<Value>(trimmed)
            .ok()
            .and_then(|v| v.get("id").cloned());

        let response = client
            .post(url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .body(trimmed.to_string())
            .send()
            .await;

        match response {
            Ok(resp) => {
                let status = resp.status();
                let bytes = resp.bytes().await.unwrap_or_default();
                if status.as_u16() == 202 || bytes.is_empty() {
                    continue;
                }
                if !status.is_success() {
                    if let Some(id) = parsed_id {
                        let err_frame = jsonrpc_error(
                            id,
                            -32000,
                            &format!(
                                "Daily MCP server returned HTTP {}: {}",
                                status.as_u16(),
                                String::from_utf8_lossy(&bytes)
                            ),
                        );
                        write_stdio_json(&mut stdout, &err_frame).await?;
                    }
                    continue;
                }
                if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
                    write_stdio_json(&mut stdout, &value).await?;
                }
            }
            Err(error) => {
                if let Some(id) = parsed_id {
                    let err_frame = jsonrpc_error(
                        id,
                        -32000,
                        &format!("Daily MCP bridge HTTP request failed: {error}"),
                    );
                    write_stdio_json(&mut stdout, &err_frame).await?;
                }
            }
        }
    }

    Ok(())
}

async fn write_stdio_json<W: tokio::io::AsyncWrite + Unpin>(
    stdout: &mut W,
    value: &Value,
) -> Result<(), String> {
    let encoded =
        serde_json::to_vec(value).map_err(|error| format!("MCP stdio encode error: {error}"))?;
    stdout
        .write_all(&encoded)
        .await
        .map_err(|error| format!("MCP stdio write error: {error}"))?;
    stdout
        .write_all(b"\n")
        .await
        .map_err(|error| format!("MCP stdio write error: {error}"))?;
    stdout
        .flush()
        .await
        .map_err(|error| format!("MCP stdio flush error: {error}"))
}
