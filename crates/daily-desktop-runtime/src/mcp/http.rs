//! Loopback Streamable HTTP transport for the local Daily MCP server.

use super::{handle_jsonrpc_message, McpTurns};
use crate::runtime::context::RuntimeContext;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(30);

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

fn valid_loopback_host(host: &str, port: u16) -> bool {
    let normalized = host.trim().to_ascii_lowercase();
    normalized == format!("127.0.0.1:{port}")
        || normalized == format!("localhost:{port}")
        || normalized == format!("[::1]:{port}")
}

fn valid_loopback_origin(origin: &str) -> bool {
    let normalized = origin.trim().to_ascii_lowercase();
    normalized.starts_with("http://127.0.0.1:")
        || normalized == "http://127.0.0.1"
        || normalized.starts_with("http://localhost:")
        || normalized == "http://localhost"
        || normalized.starts_with("http://[::1]:")
        || normalized == "http://[::1]"
}

pub(super) async fn handle_connection(
    stream: TcpStream,
    port: u16,
    app: RuntimeContext,
    turns: McpTurns,
) {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    loop {
        let request =
            match tokio::time::timeout(HEADER_READ_TIMEOUT, read_http_request(&mut reader)).await {
                Ok(Ok(Some(req))) => req,
                Ok(Ok(None)) => break,
                Ok(Err(HttpParseError::PayloadTooLarge)) => {
                    let _ = write_http_response(
                        &mut write_half,
                        413,
                        "Payload Too Large",
                        "application/json",
                        b"{\"error\":\"Payload too large\"}",
                        true,
                    )
                    .await;
                    break;
                }
                Ok(Err(HttpParseError::BadRequest(msg))) => {
                    let body = json!({ "error": msg }).to_string();
                    let _ = write_http_response(
                        &mut write_half,
                        400,
                        "Bad Request",
                        "application/json",
                        body.as_bytes(),
                        true,
                    )
                    .await;
                    break;
                }
                Err(_) | Ok(Err(HttpParseError::Io)) => break,
            };

        let close_after = request
            .headers
            .get("connection")
            .is_some_and(|v| v.eq_ignore_ascii_case("close"));

        // 1. DNS rebinding protection: verify Host & optional Origin.
        let host_ok = request
            .headers
            .get("host")
            .is_some_and(|host| valid_loopback_host(host, port));
        let origin_ok = request
            .headers
            .get("origin")
            .is_none_or(|origin| valid_loopback_origin(origin));
        if !host_ok || !origin_ok {
            let _ = write_http_response(
                &mut write_half,
                403,
                "Forbidden",
                "application/json",
                b"{\"error\":\"Forbidden host or origin\"}",
                true,
            )
            .await;
            break;
        }

        // 2. Authenticate Bearer token against registered sessions.
        let scope = request
            .headers
            .get("authorization")
            .and_then(|value| {
                value
                    .strip_prefix("Bearer ")
                    .or_else(|| value.strip_prefix("bearer "))
            })
            .map(str::trim)
            .and_then(|presented| {
                let guard = turns.lock().ok()?;
                guard.iter().find_map(|(token, scope)| {
                    (constant_time_eq(token.as_bytes(), presented.as_bytes())
                        && !*scope.closed.borrow())
                    .then(|| scope.clone())
                })
            });
        let Some(scope) = scope else {
            let _ = write_http_response(
                &mut write_half,
                401,
                "Unauthorized",
                "application/json",
                b"{\"error\":\"Unauthorized\"}",
                close_after,
            )
            .await;
            if close_after {
                break;
            }
            continue;
        };

        // 3. Route path and method.
        let path = request.path.split('?').next().unwrap_or(&request.path);
        if path != "/mcp" {
            let _ = write_http_response(
                &mut write_half,
                404,
                "Not Found",
                "application/json",
                b"{\"error\":\"Not found\"}",
                close_after,
            )
            .await;
            if close_after {
                break;
            }
            continue;
        }

        match request.method.as_str() {
            "DELETE" => {
                let _ =
                    write_http_response(&mut write_half, 204, "No Content", "", b"", close_after)
                        .await;
            }
            "POST" => {
                let message: Value = match serde_json::from_slice(&request.body) {
                    Ok(val) => val,
                    Err(error) => {
                        let body = json!({
                            "jsonrpc": "2.0",
                            "id": Value::Null,
                            "error": { "code": -32700, "message": format!("Parse error: {error}") }
                        })
                        .to_string();
                        let _ = write_http_response(
                            &mut write_half,
                            400,
                            "Bad Request",
                            "application/json",
                            body.as_bytes(),
                            close_after,
                        )
                        .await;
                        if close_after {
                            break;
                        }
                        continue;
                    }
                };
                match handle_jsonrpc_message(&app, &scope, message).await {
                    Some(reply) => {
                        let body = reply.to_string();
                        let _ = write_http_response(
                            &mut write_half,
                            200,
                            "OK",
                            "application/json",
                            body.as_bytes(),
                            close_after,
                        )
                        .await;
                    }
                    None => {
                        let _ = write_http_response(
                            &mut write_half,
                            202,
                            "Accepted",
                            "",
                            b"",
                            close_after,
                        )
                        .await;
                    }
                }
            }
            _ => {
                let _ = write_http_response(
                    &mut write_half,
                    405,
                    "Method Not Allowed",
                    "application/json",
                    b"{\"error\":\"Method not allowed\"}",
                    close_after,
                )
                .await;
            }
        }

        if close_after {
            break;
        }
    }
}

struct HttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

enum HttpParseError {
    BadRequest(String),
    PayloadTooLarge,
    Io,
}

async fn read_http_request<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
) -> Result<Option<HttpRequest>, HttpParseError> {
    let mut header_bytes = Vec::new();
    let mut line = String::new();

    let n = reader
        .read_line(&mut line)
        .await
        .map_err(|_| HttpParseError::Io)?;
    if n == 0 {
        return Ok(None);
    }
    header_bytes.extend_from_slice(line.as_bytes());
    if header_bytes.len() > MAX_HEADER_BYTES {
        return Err(HttpParseError::BadRequest("Headers too large".into()));
    }
    let request_line = line.trim_end_matches(['\r', '\n']);
    let mut parts = request_line.split_whitespace();
    let Some(method) = parts.next() else {
        return Err(HttpParseError::BadRequest("Missing HTTP method".into()));
    };
    let Some(path) = parts.next() else {
        return Err(HttpParseError::BadRequest("Missing HTTP path".into()));
    };
    let method = method.to_string();
    let path = path.to_string();

    let mut headers = HashMap::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|_| HttpParseError::Io)?;
        if n == 0 {
            return Err(HttpParseError::BadRequest(
                "Unexpected EOF in headers".into(),
            ));
        }
        header_bytes.extend_from_slice(line.as_bytes());
        if header_bytes.len() > MAX_HEADER_BYTES {
            return Err(HttpParseError::BadRequest("Headers too large".into()));
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }

    let body = if headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        read_chunked_body(reader).await?
    } else if let Some(len_str) = headers.get("content-length") {
        let len: usize = len_str
            .parse()
            .map_err(|_| HttpParseError::BadRequest("Invalid Content-Length".into()))?;
        if len > MAX_BODY_BYTES {
            return Err(HttpParseError::PayloadTooLarge);
        }
        let mut buf = vec![0u8; len];
        reader
            .read_exact(&mut buf)
            .await
            .map_err(|_| HttpParseError::Io)?;
        buf
    } else {
        Vec::new()
    };

    Ok(Some(HttpRequest {
        method,
        path,
        headers,
        body,
    }))
}

async fn read_chunked_body<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
) -> Result<Vec<u8>, HttpParseError> {
    let mut out = Vec::new();
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|_| HttpParseError::Io)?;
        if n == 0 {
            return Err(HttpParseError::BadRequest(
                "Unexpected EOF in chunked body".into(),
            ));
        }
        let size_hex = line
            .trim_end_matches(['\r', '\n'])
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let chunk_size = usize::from_str_radix(size_hex, 16)
            .map_err(|_| HttpParseError::BadRequest("Invalid chunk size".into()))?;
        if chunk_size == 0 {
            loop {
                line.clear();
                let n = reader
                    .read_line(&mut line)
                    .await
                    .map_err(|_| HttpParseError::Io)?;
                if n == 0 || line.trim_end_matches(['\r', '\n']).is_empty() {
                    break;
                }
            }
            break;
        }
        if out.len().saturating_add(chunk_size) > MAX_BODY_BYTES {
            return Err(HttpParseError::PayloadTooLarge);
        }
        let start = out.len();
        out.resize(start + chunk_size, 0);
        reader
            .read_exact(&mut out[start..])
            .await
            .map_err(|_| HttpParseError::Io)?;
        let mut crlf = [0u8; 2];
        reader
            .read_exact(&mut crlf)
            .await
            .map_err(|_| HttpParseError::Io)?;
    }
    Ok(out)
}

async fn write_http_response<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &[u8],
    close: bool,
) -> std::io::Result<()> {
    let conn = if close { "close" } else { "keep-alive" };
    let mut header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: {conn}\r\n",
        body.len()
    );
    if !content_type.is_empty() {
        header.push_str(&format!("Content-Type: {content_type}\r\n"));
    }
    header.push_str("\r\n");
    writer.write_all(header.as_bytes()).await?;
    if !body.is_empty() {
        writer.write_all(body).await?;
    }
    writer.flush().await
}
