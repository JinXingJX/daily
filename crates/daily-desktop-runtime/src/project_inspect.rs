use crate::agent::AgentStore;
use crate::fs_utils::read_limited_utf8;
use crate::fs_utils::sandbox::{is_app_private_relative_path, resolve_workspace_file_path};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const MAX_DIRECTORY_ENTRIES: usize = 500;
const MAX_READ_BYTES: usize = 512 * 1024;
const MAX_DISPLAY_BYTES: usize = 128 * 1024;
const MAX_DIFF_BYTES: usize = 256 * 1024;
const SKIPPED_DIRECTORIES: &[&str] = &[".git", "node_modules", "target", "dist", "out", "release"];

#[derive(Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct ProjectListFilesInput {
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub project_id: Option<String>,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub checkout_id: Option<String>,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub path: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct ProjectFileEntry {
    pub name: String,
    pub relative_path: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Clone, Debug, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct ProjectDirectoryView {
    pub root_path: String,
    pub relative_path: String,
    pub entries: Vec<ProjectFileEntry>,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct ProjectReadFileInput {
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub project_id: Option<String>,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub checkout_id: Option<String>,
    pub path: String,
}

#[derive(Clone, Debug, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct ProjectFileContentView {
    pub path: String,
    pub content: String,
    pub truncated: bool,
    pub bytes: usize,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct ProjectGitChangesInput {
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub project_id: Option<String>,
    #[serde(default)]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub checkout_id: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct ProjectGitFileChange {
    pub path: String,
    pub status: String,
    pub staged: bool,
}

#[derive(Clone, Debug, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct ProjectGitChangesView {
    pub is_repo: bool,
    pub root_path: String,
    pub branch: Option<String>,
    pub files: Vec<ProjectGitFileChange>,
    pub diff: String,
    pub truncated: bool,
}

fn resolve_inspect_root(
    store: &AgentStore,
    project_id: Option<&str>,
    checkout_id: Option<&str>,
) -> Result<PathBuf, String> {
    if let Some(id) = project_id.map(str::trim).filter(|value| !value.is_empty()) {
        let state = store
            .state
            .lock()
            .map_err(|_| "Application state is unavailable.".to_string())?;
        let project = state
            .projects
            .iter()
            .find(|project| project.id == id)
            .ok_or_else(|| "Local project was not found.".to_string())?;
        if let Some(checkout_id) = checkout_id {
            return crate::worktrees::project_checkout_root(
                &store.project_root,
                project,
                checkout_id,
            );
        }
        let canonical = fs::canonicalize(Path::new(&project.path)).map_err(|error| {
            format!(
                "Failed to resolve project directory {}: {error}",
                project.path
            )
        })?;
        if !canonical.is_dir() {
            return Err(format!(
                "Project path is not a directory: {}",
                canonical.display()
            ));
        }
        return Ok(canonical);
    }
    if checkout_id.is_some() {
        return Err("Select a project for this checkout.".into());
    }
    Ok(store.project_root.clone())
}

pub fn list_files(
    store: &AgentStore,
    input: ProjectListFilesInput,
) -> Result<ProjectDirectoryView, String> {
    let root = resolve_inspect_root(
        store,
        input.project_id.as_deref(),
        input.checkout_id.as_deref(),
    )?;
    let relative = input
        .path
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(".");
    let dir = resolve_workspace_file_path(&root, relative)?;
    if !dir.is_dir() {
        return Err(format!("{relative} is not a directory."));
    }

    let mut entries = Vec::new();
    for entry in fs::read_dir(&dir)
        .map_err(|error| format!("Failed to list directory {relative}: {error}"))?
    {
        let Ok(entry) = entry else { continue };
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let file_name = entry.file_name();
        if is_app_private_relative_path(Path::new(&file_name)) {
            continue;
        }
        let name = file_name.to_string_lossy().into_owned();
        let is_dir = file_type.is_dir();
        if is_dir && SKIPPED_DIRECTORIES.contains(&name.as_str()) {
            continue;
        }
        let path = entry.path();
        let rel = path
            .strip_prefix(&root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| name.clone());
        let size = if is_dir {
            0
        } else {
            entry.metadata().map(|m| m.len()).unwrap_or(0)
        };
        entries.push(ProjectFileEntry {
            name,
            relative_path: rel,
            is_dir,
            size,
        });
    }

    entries.sort_by(|left, right| {
        right
            .is_dir
            .cmp(&left.is_dir)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
            .then_with(|| left.name.cmp(&right.name))
    });
    entries.truncate(MAX_DIRECTORY_ENTRIES);

    let normalized_relative = dir
        .strip_prefix(&root)
        .map(|p| {
            let text = p.to_string_lossy().replace('\\', "/");
            if text.is_empty() {
                ".".to_string()
            } else {
                text
            }
        })
        .unwrap_or_else(|_| ".".to_string());

    Ok(ProjectDirectoryView {
        root_path: root.display().to_string(),
        relative_path: normalized_relative,
        entries,
    })
}

pub fn read_file(
    store: &AgentStore,
    input: ProjectReadFileInput,
) -> Result<ProjectFileContentView, String> {
    let root = resolve_inspect_root(
        store,
        input.project_id.as_deref(),
        input.checkout_id.as_deref(),
    )?;
    let relative = input.path.trim();
    if relative.is_empty() {
        return Err("File path is required.".into());
    }
    let path = resolve_workspace_file_path(&root, relative)?;
    if !path.is_file() {
        return Err(format!("{relative} is not a file."));
    }
    let raw = read_limited_utf8(&path, MAX_READ_BYTES, "project file")?;
    let bytes = raw.len();
    let (content, truncated) = truncate_utf8(&raw, MAX_DISPLAY_BYTES);
    let display_path = path
        .strip_prefix(&root)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| relative.to_string());

    Ok(ProjectFileContentView {
        path: display_path,
        content,
        truncated,
        bytes,
    })
}

pub fn git_changes(
    store: &AgentStore,
    input: ProjectGitChangesInput,
) -> Result<ProjectGitChangesView, String> {
    let root = resolve_inspect_root(
        store,
        input.project_id.as_deref(),
        input.checkout_id.as_deref(),
    )?;
    let root_path = root.display().to_string();

    let inside = run_git(&root, &["rev-parse", "--is-inside-work-tree"]);
    if !inside
        .as_deref()
        .is_some_and(|out| out.trim().eq_ignore_ascii_case("true"))
    {
        return Ok(ProjectGitChangesView {
            is_repo: false,
            root_path,
            branch: None,
            files: Vec::new(),
            diff: String::new(),
            truncated: false,
        });
    }

    let branch = run_git(&root, &["rev-parse", "--abbrev-ref", "HEAD"])
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());

    let status_out = run_git(&root, &["status", "--porcelain=v1", "-uall"]).unwrap_or_default();
    let files = parse_porcelain_status(&status_out);

    let staged_diff = run_git(&root, &["diff", "--cached", "--no-color"]).unwrap_or_default();
    let worktree_diff = run_git(&root, &["diff", "--no-color"]).unwrap_or_default();
    let combined = match (
        staged_diff.trim().is_empty(),
        worktree_diff.trim().is_empty(),
    ) {
        (true, true) => String::new(),
        (false, true) => staged_diff,
        (true, false) => worktree_diff,
        (false, false) => format!("{staged_diff}\n{worktree_diff}"),
    };
    let (diff, truncated) = truncate_utf8(&combined, MAX_DIFF_BYTES);

    Ok(ProjectGitChangesView {
        is_repo: true,
        root_path,
        branch,
        files,
        diff,
        truncated,
    })
}

fn run_git(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn parse_porcelain_status(output: &str) -> Vec<ProjectGitFileChange> {
    output
        .lines()
        .filter_map(|line| {
            if line.len() < 4 {
                return None;
            }
            let bytes = line.as_bytes();
            let x = bytes[0] as char;
            let y = bytes[1] as char;
            let raw_path = line[3..].trim();
            if raw_path.is_empty() {
                return None;
            }
            let path = raw_path
                .split(" -> ")
                .last()
                .unwrap_or(raw_path)
                .trim_matches('"')
                .to_string();
            let staged = x != ' ' && x != '?';
            let status = if x == '?' && y == '?' {
                "?"
            } else if x == 'D' || y == 'D' {
                "D"
            } else if x == 'A' || y == 'A' {
                "A"
            } else if x == 'R' || y == 'R' {
                "R"
            } else {
                "M"
            };
            Some(ProjectGitFileChange {
                path,
                status: status.to_string(),
                staged,
            })
        })
        .collect()
}

fn truncate_utf8(input: &str, max_bytes: usize) -> (String, bool) {
    if input.len() <= max_bytes {
        return (input.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    (input[..end].to_string(), true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::DailyRuntime;

    #[test]
    fn list_read_and_non_repo_git_changes_respect_sandbox() {
        let runtime = DailyRuntime::test_runtime();
        let project_dir = std::env::temp_dir().join(format!(
            "daily-inspect-test-{}",
            crate::util::unique_stamp()
        ));
        fs::create_dir_all(project_dir.join("src")).unwrap();
        fs::create_dir_all(project_dir.join(".daily")).unwrap();
        fs::write(project_dir.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(project_dir.join("README.md"), "# Demo\n").unwrap();
        fs::write(project_dir.join(".daily/secret.json"), "{}").unwrap();

        let project_id = {
            let mut state = runtime.handle.store.state.lock().unwrap();
            state
                .add_project(project_dir.to_str().unwrap(), Some("Demo"))
                .unwrap()
        };

        let listed = list_files(
            &runtime.handle.store,
            ProjectListFilesInput {
                project_id: Some(project_id.clone()),
                checkout_id: None,
                path: None,
            },
        )
        .unwrap();
        assert_eq!(listed.relative_path, ".");
        assert_eq!(listed.entries.len(), 2);
        assert!(listed.entries[0].is_dir);
        assert_eq!(listed.entries[0].name, "src");
        assert_eq!(listed.entries[1].name, "README.md");

        let read = read_file(
            &runtime.handle.store,
            ProjectReadFileInput {
                project_id: Some(project_id.clone()),
                checkout_id: None,
                path: "src/main.rs".into(),
            },
        )
        .unwrap();
        assert_eq!(read.content, "fn main() {}\n");
        assert!(!read.truncated);

        assert!(read_file(
            &runtime.handle.store,
            ProjectReadFileInput {
                project_id: Some(project_id.clone()),
                checkout_id: None,
                path: "../outside.txt".into(),
            },
        )
        .is_err());

        let changes = git_changes(
            &runtime.handle.store,
            ProjectGitChangesInput {
                project_id: Some(project_id),
                checkout_id: None,
            },
        )
        .unwrap();
        assert!(!changes.is_repo);
        assert!(changes.files.is_empty());

        let _ = fs::remove_dir_all(project_dir);
        let _ = fs::remove_dir_all(runtime.project_root());
    }
}
