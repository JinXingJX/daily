//! Central descriptor for harness-specific ACP protocol quirks and diagnostics.
//!
//! Keeping all `HarnessKind`-specific branches here avoids scattering provider checks
//! across probe, session setup, prompt execution, and permission handling.

use super::acp_harness::AcpProtocol;
use super::{HarnessConfig, HarnessKind};
use serde_json::Value;

/// Preferred ACP protocol version to negotiate during `initialize`.
pub(super) fn preferred_protocol_version(kind: HarnessKind) -> u64 {
    match kind {
        // Antigravity's documented ACP endpoint uses the v1 prompt lifecycle.
        HarnessKind::AntigravityAcp => 1,
        HarnessKind::DailyNative
        | HarnessKind::ClaudeAcp
        | HarnessKind::CodexAcp
        | HarnessKind::CustomAcp => 2,
    }
}

/// Returns extra CLI arguments required when spawning an ACP session.
pub(super) fn session_args(config: &HarnessConfig, router_or_worker: bool) -> Vec<String> {
    let mut args = config.args.clone();
    if config.kind == HarnessKind::AntigravityAcp
        && config.expose_mcp
        && router_or_worker
        && !args.iter().any(|arg| arg == "--process-per-session")
    {
        args.push("--process-per-session".into());
    }
    args
}

/// Selects an advertised ACP authentication method to run automatically, if any.
pub(super) fn pick_auth_method(
    protocol: AcpProtocol,
    kind: HarnessKind,
    init_result: &Value,
) -> Option<String> {
    if kind != HarnessKind::AntigravityAcp {
        return None;
    }
    let field = match protocol {
        AcpProtocol::V1 => "id",
        AcpProtocol::V2 => "methodId",
    };
    init_result["authMethods"]
        .as_array()?
        .iter()
        .any(|method| method[field] == "oauth-personal")
        .then(|| "oauth-personal".into())
}

/// Extracts the Daily MCP tool name from an ACP permission request payload.
pub(super) fn declared_daily_mcp_tool(kind: HarnessKind, tool_call: &Value) -> Option<&str> {
    let meta = &tool_call["_meta"];
    let raw = &tool_call["rawInput"];
    if meta["mcpServer"] == "daily" {
        meta["mcpTool"].as_str()
    } else if raw["ServerName"] == "daily" {
        raw["ToolName"].as_str()
    } else if kind == HarnessKind::AntigravityAcp {
        // agy reports MCP permission requests by server-prefixed tool title.
        tool_call["title"]
            .as_str()
            .and_then(|title| title.strip_prefix("Run mcp_daily_"))
            .map(|name| name.trim_end_matches('?'))
    } else {
        None
    }
}

/// Returns whether a completed ACP prompt text actually represents an inline failure banner.
pub(super) fn is_failed_precondition_output(kind: HarnessKind, text: &str) -> bool {
    kind == HarnessKind::AntigravityAcp && text.trim().starts_with("⚠ FAILED_PRECONDITION (code ")
}

pub(super) fn missing_binary_hint(config: &HarnessConfig) -> String {
    match config.kind {
        HarnessKind::AntigravityAcp => format!(
            "Executable '{}' was not found. Install Antigravity CLI (agy >= 1.5.0) or configure the full binary path.",
            config.command
        ),
        HarnessKind::ClaudeAcp => format!(
            "Executable '{}' was not found. Install claude-agent-acp (e.g. npm i -g @zed-industries/claude-agent-acp) or set a custom command path.",
            config.command
        ),
        HarnessKind::CodexAcp => format!(
            "Executable '{}' was not found. Install codex-acp or set a custom command path.",
            config.command
        ),
        HarnessKind::CustomAcp => format!(
            "ACP executable '{}' was not found on PATH.",
            config.command
        ),
        HarnessKind::DailyNative => "Daily Native harness does not use an external binary.".into(),
    }
}

pub(super) fn classify_init_error(kind: HarnessKind, error: &str, diag: &str) -> String {
    let combined = format!("{error} {diag}").to_ascii_lowercase();
    if kind == HarnessKind::AntigravityAcp
        && (combined.contains("unknown command")
            || combined.contains("unrecognized subcommand")
            || combined.contains("usage: agy")
            || combined.contains("unknown option"))
    {
        return "Your installed `agy` CLI does not support `agy acp` yet (requires agy >= 1.5.0). Update Antigravity CLI or point this harness to an ACP-capable binary.".into();
    }
    if diag.is_empty() || error.contains(diag) {
        error.to_string()
    } else {
        format!("{error} ({diag})")
    }
}
