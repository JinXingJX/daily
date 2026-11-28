//! Read-only workspace tools offered to chat agents: list a directory, read a text file, and
//! search file contents. Paths go through the same sandbox as plugin workspace APIs, so
//! traversal, symlink escapes, and the private `.daily` directory are rejected.

use crate::fs_utils::read_limited_utf8;
use crate::fs_utils::sandbox::{is_app_private_relative_path, resolve_workspace_file_path};
#[cfg(test)]
use crate::limits::APP_PRIVATE_DIR_NAME;
use daily_agent_core::{AgentTool, AgentToolCall, AgentToolExecution, AgentToolResult, ToolCancel};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(crate) const WORKSPACE_LIST_TOOL_ID: &str = "workspace.list";
pub(crate) const WORKSPACE_READ_TOOL_ID: &str = "workspace.read";
pub(crate) const WORKSPACE_SEARCH_TOOL_ID: &str = "workspace.search";
pub(crate) const BOARD_LIST_TOOL_ID: &str = "board.list";
pub(crate) const BOARD_READ_TOOL_ID: &str = "board.read";
pub(crate) const BOARD_PROPOSE_TOOL_ID: &str = "board.propose";

const MAX_LIST_ENTRIES: usize = 500;
const MAX_READ_FILE_BYTES: usize = 2 * 1024 * 1024;
const DEFAULT_READ_LINES: usize = 400;
const MAX_READ_LINES: usize = 2_000;
const MAX_OBSERVATION_CHARS: usize = 60_000;
const MAX_SEARCH_MATCHES: usize = 200;
const MAX_SEARCH_FILES: usize = 5_000;
const MAX_SEARCH_FILE_BYTES: u64 = 1024 * 1024;
/// A workspace tool that takes longer than this is reported to the model as failed.
const TOOL_TIMEOUT: Duration = Duration::from_secs(60);
/// Directories that are almost never useful to search and can be huge.
const SKIPPED_DIRECTORIES: &[&str] = &[".git", "node_modules", "target", "dist", "out", "release"];

/// Builds the workspace tools bound to `root`. They only read, so several calls of one model
/// response run at the same time, on the blocking thread pool.
pub(crate) fn workspace_tools(root: &Path) -> Vec<AgentTool> {
    let list_root = root.to_path_buf();
    let read_root = root.to_path_buf();
    let search_root = root.to_path_buf();
    let board_list_root = root.to_path_buf();
    let board_read_root = root.to_path_buf();
    let board_propose_root = root.to_path_buf();
    let mut tools = vec![
        AgentTool::blocking(
            WORKSPACE_LIST_TOOL_ID,
            "List workspace directory",
            "Lists files and folders in a workspace directory (relative path, default the workspace root).",
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Directory relative to the workspace root. Defaults to \".\"." }
                }
            }),
            move |call, _cancel| completed(list_directory(&list_root, string_arg(&call, "path").unwrap_or("."))),
        ),
        AgentTool::blocking(
            WORKSPACE_READ_TOOL_ID,
            "Read workspace file",
            "Reads a UTF-8 text file from the workspace, optionally a range of lines.",
            json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File path relative to the workspace root." },
                    "startLine": { "type": "integer", "minimum": 1, "description": "First line to return (1-based). Defaults to 1." },
                    "maxLines": { "type": "integer", "minimum": 1, "maximum": MAX_READ_LINES, "description": "Maximum number of lines to return." }
                },
                "required": ["path"]
            }),
            move |call, _cancel| {
                let path = string_arg(&call, "path").ok_or("workspace.read requires path.")?;
                completed(read_file(
                    &read_root,
                    path,
                    usize_arg(&call, "startLine").unwrap_or(1),
                    usize_arg(&call, "maxLines").unwrap_or(DEFAULT_READ_LINES),
                ))
            },
        ),
        AgentTool::blocking(
            WORKSPACE_SEARCH_TOOL_ID,
            "Search workspace files",
            "Finds lines containing a text (case-insensitive) in workspace text files.",
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Text to look for." },
                    "path": { "type": "string", "description": "Directory to search, relative to the workspace root. Defaults to \".\"." }
                },
                "required": ["query"]
            }),
            move |call, cancel| {
                let query = string_arg(&call, "query").ok_or("workspace.search requires query.")?;
                completed(search_files(
                    &search_root,
                    string_arg(&call, "path").unwrap_or("."),
                    query,
                    cancel,
                ))
            },
        ),
        AgentTool::blocking(
            BOARD_LIST_TOOL_ID,
            "List workspace spatial boards",
            "Lists all spatial co-working boards in this workspace.",
            json!({ "type": "object", "properties": {} }),
            move |_call, _cancel| {
                completed(
                    crate::boards::list(&board_list_root)
                        .and_then(|v| serde_json::to_string_pretty(&v).map_err(|e| e.to_string())),
                )
            },
        ),
        AgentTool::blocking(
            BOARD_READ_TOOL_ID,
            "Read workspace spatial board",
            "Reads a spatial board's nodes, sovereignty locks (including human_locked), and connecting edges.",
            json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string", "description": "Board id. Defaults to \"main\"." }
                }
            }),
            move |call, _cancel| {
                let id = string_arg(&call, "id").unwrap_or(crate::boards::DEFAULT_BOARD_ID);
                completed(
                    crate::boards::get_doc(&board_read_root, id)
                        .and_then(|d| serde_json::to_string_pretty(&d).map_err(|e| e.to_string())),
                )
            },
        ),
    ]
    .into_iter()
    .map(|tool| tool.parallel_safe().with_timeout(TOOL_TIMEOUT))
    .collect::<Vec<_>>();

    // board.propose mutates the board in the AgentProvisional ghost layer, so it is serialized.
    tools.push(
        AgentTool::blocking(
            BOARD_PROPOSE_TOOL_ID,
            "Propose provisional nodes and edges on a spatial board",
            "Adds or updates provisional nodes and evidence edges on a spatial board without overwriting human_locked nodes.",
            json!({
                "type": "object",
                "properties": {
                    "boardId": { "type": "string", "description": "Target board id. Defaults to \"main\"." },
                    "nodes": { "type": "array", "description": "Provisional nodes to place on the board." },
                    "edges": { "type": "array", "description": "Provisional edges linking nodes on the board." }
                }
            }),
            move |call, _cancel| {
                let parsed = serde_json::from_value(call.input.clone())
                    .map_err(|e| format!("Invalid board.propose input: {e}"));
                completed(parsed.and_then(|input| {
                    crate::boards::apply_proposal(&board_propose_root, input)
                        .and_then(|d| serde_json::to_string_pretty(&d).map_err(|e| e.to_string()))
                }))
            },
        )
        .with_timeout(TOOL_TIMEOUT),
    );

    tools
}

fn completed(result: Result<String, String>) -> Result<AgentToolExecution, String> {
    // Tool errors go back to the model as observations so it can correct the path or query.
    let text = result.unwrap_or_else(|error| format!("Error: {error}"));
    Ok(AgentToolExecution::Completed(AgentToolResult::new(
        truncate(text),
    )))
}

fn string_arg<'a>(call: &'a AgentToolCall, key: &str) -> Option<&'a str> {
    call.input
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn usize_arg(call: &AgentToolCall, key: &str) -> Option<usize> {
    call.input
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|value| usize::try_from(value).ok())
}

fn truncate(text: String) -> String {
    if text.chars().count() <= MAX_OBSERVATION_CHARS {
        return text;
    }
    let mut truncated = text.chars().take(MAX_OBSERVATION_CHARS).collect::<String>();
    truncated.push_str("\n[output truncated]");
    truncated
}

fn list_directory(root: &Path, relative: &str) -> Result<String, String> {
    let path = resolve_workspace_file_path(root, relative)?;
    if !path.is_dir() {
        return Err(format!("{relative} is not a directory."));
    }
    let mut entries = fs::read_dir(&path)
        .map_err(|error| format!("Failed to list {relative}: {error}"))?
        .filter_map(Result::ok)
        .filter(|entry| !is_app_private_relative_path(Path::new(&entry.file_name())))
        .filter_map(|entry| {
            let file_type = entry.file_type().ok()?;
            if file_type.is_symlink() {
                return None;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            Some(if file_type.is_dir() {
                format!("{name}/")
            } else {
                let size = entry.metadata().map(|metadata| metadata.len()).unwrap_or(0);
                format!("{name} ({size} bytes)")
            })
        })
        .collect::<Vec<_>>();
    entries.sort();
    let total = entries.len();
    entries.truncate(MAX_LIST_ENTRIES);
    let mut output = format!("{relative}: {total} entries\n{}", entries.join("\n"));
    if total > MAX_LIST_ENTRIES {
        output.push_str(&format!(
            "\n[{} more entries not shown]",
            total - MAX_LIST_ENTRIES
        ));
    }
    Ok(output)
}

fn read_file(
    root: &Path,
    relative: &str,
    start_line: usize,
    max_lines: usize,
) -> Result<String, String> {
    let path = resolve_workspace_file_path(root, relative)?;
    if !path.is_file() {
        return Err(format!("{relative} is not a file."));
    }
    let content = read_limited_utf8(&path, MAX_READ_FILE_BYTES, "workspace file")?;
    let start = start_line.max(1);
    let max_lines = max_lines.clamp(1, MAX_READ_LINES);
    let lines = content.lines().collect::<Vec<_>>();
    let selected = lines
        .iter()
        .enumerate()
        .skip(start - 1)
        .take(max_lines)
        .map(|(index, line)| format!("{:>5}  {line}", index + 1))
        .collect::<Vec<_>>();
    let shown_end = (start - 1 + selected.len()).min(lines.len());
    let mut output = format!(
        "{relative} (lines {start}-{shown_end} of {})\n{}",
        lines.len(),
        selected.join("\n")
    );
    if shown_end < lines.len() {
        output.push_str(&format!(
            "\n[{} more lines; call again with startLine={}]",
            lines.len() - shown_end,
            shown_end + 1
        ));
    }
    Ok(output)
}

fn search_files(
    root: &Path,
    relative: &str,
    query: &str,
    cancel: &ToolCancel,
) -> Result<String, String> {
    let start = resolve_workspace_file_path(root, relative)?;
    if !start.is_dir() {
        return Err(format!("{relative} is not a directory."));
    }
    let needle = query.to_lowercase();
    let mut matches = Vec::new();
    let mut files_seen = 0usize;
    let mut stack = vec![start];
    while let Some(directory) = stack.pop() {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        let mut entries = entries.filter_map(Result::ok).collect::<Vec<_>>();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let name = entry.file_name();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() || is_app_private_relative_path(Path::new(&name)) {
                continue;
            }
            let path = entry.path();
            if file_type.is_dir() {
                if !SKIPPED_DIRECTORIES.iter().any(|skipped| name == *skipped) {
                    stack.push(path);
                }
                continue;
            }
            if cancel.is_cancelled() {
                return Err("The search was stopped.".into());
            }
            files_seen += 1;
            if files_seen > MAX_SEARCH_FILES {
                matches.push(format!("[stopped after {MAX_SEARCH_FILES} files]"));
                return Ok(format_matches(query, matches));
            }
            if entry.metadata().map(|m| m.len()).unwrap_or(u64::MAX) > MAX_SEARCH_FILE_BYTES {
                continue;
            }
            // Binary and non-UTF-8 files are skipped.
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            let display = display_path(root, &path);
            for (index, line) in content.lines().enumerate() {
                if line.to_lowercase().contains(&needle) {
                    let line = line.trim();
                    let line = if line.chars().count() > 240 {
                        format!("{}…", line.chars().take(240).collect::<String>())
                    } else {
                        line.to_string()
                    };
                    matches.push(format!("{display}:{}: {line}", index + 1));
                    if matches.len() >= MAX_SEARCH_MATCHES {
                        matches.push(format!("[stopped after {MAX_SEARCH_MATCHES} matches]"));
                        return Ok(format_matches(query, matches));
                    }
                }
            }
        }
    }
    Ok(format_matches(query, matches))
}

fn format_matches(query: &str, matches: Vec<String>) -> String {
    if matches.is_empty() {
        format!("No matches for \"{query}\".")
    } else {
        format!("Matches for \"{query}\":\n{}", matches.join("\n"))
    }
}

fn display_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .map(PathBuf::from)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn call(tool: &AgentTool, input: Value) -> String {
        match tool
            .execute(AgentToolCall {
                invocation: None,
                delegated_scope: None,
                tool_id: tool.id.clone(),
                rationale: String::new(),
                input,
            })
            .await
            .unwrap()
        {
            AgentToolExecution::Completed(result) => result.observation,
            AgentToolExecution::Pending(_) => panic!("workspace tools never pause"),
        }
    }

    #[tokio::test]
    async fn tools_list_read_and_search_inside_the_workspace_only() {
        let root = std::env::temp_dir().join(format!(
            "daily-workspace-tools-{}",
            crate::util::unique_stamp()
        ));
        fs::create_dir_all(root.join("notes")).unwrap();
        fs::create_dir_all(root.join(APP_PRIVATE_DIR_NAME)).unwrap();
        fs::write(root.join("notes/plan.md"), "alpha\nNeedle here\ngamma\n").unwrap();
        fs::write(root.join(APP_PRIVATE_DIR_NAME).join("secret.txt"), "needle").unwrap();
        let root = root.canonicalize().unwrap();
        let tools = workspace_tools(&root);

        let listing = call(&tools[0], json!({})).await;
        assert!(listing.contains("notes/"));
        assert!(!listing.contains(APP_PRIVATE_DIR_NAME));

        let read = call(
            &tools[1],
            json!({ "path": "notes/plan.md", "startLine": 2, "maxLines": 1 }),
        )
        .await;
        assert!(read.contains("Needle here"));
        assert!(read.contains("startLine=3"));
        assert!(call(&tools[1], json!({ "path": "../outside" }))
            .await
            .starts_with("Error:"));
        assert!(call(&tools[1], json!({ "path": ".daily/secret.txt" }))
            .await
            .starts_with("Error:"));

        let found = call(&tools[2], json!({ "query": "needle" })).await;
        assert!(found.contains("notes/plan.md:2: Needle here"));
        assert!(!found.contains("secret.txt"));

        let _ = fs::remove_dir_all(root);
    }
}
