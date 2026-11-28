use crate::agent::types::{ProjectCheckout, WorkspaceNodeKind};
use crate::agent::{AppSnapshot, LocalProject};
use crate::fs_utils::sandbox::resolve_sandboxed_path;
use crate::runtime::{context::RuntimeContext, events};
use serde::Deserialize;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

const MAX_PROJECT_CHECKOUTS: usize = 64;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CreateWorktreeSession {
    project_id: String,
    request_id: String,
}

fn worktree_dir(workspace: &Path, id: &str) -> Result<PathBuf, String> {
    if !id.strip_prefix("wt-").is_some_and(|suffix| {
        !suffix.is_empty()
            && suffix.len() <= 64
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    }) {
        return Err("Invalid checkout ID.".into());
    }
    resolve_sandboxed_path(workspace, &format!(".daily/worktrees/{id}"))
}

pub(crate) fn project_checkout_root(
    workspace: &Path,
    project: &LocalProject,
    checkout_id: &str,
) -> Result<PathBuf, String> {
    let checkout = project
        .checkouts
        .iter()
        .find(|item| item.id == checkout_id)
        .ok_or("This checkout does not belong to the selected project.")?;
    let root = worktree_dir(workspace, &checkout.id)?;
    let cwd = resolve_sandboxed_path(&root, &checkout.relative_cwd)?;
    if !root.join(".git").is_file() || !cwd.is_dir() {
        return Err(
            "This Git worktree is unavailable. Restore it before running this session.".into(),
        );
    }
    Ok(cwd)
}

pub(crate) async fn create(
    app: RuntimeContext,
    input: CreateWorktreeSession,
) -> Result<AppSnapshot, String> {
    tokio::task::spawn_blocking(move || create_sync(&app, input))
        .await
        .map_err(|error| error.to_string())?
}

fn create_sync(app: &RuntimeContext, input: CreateWorktreeSession) -> Result<AppSnapshot, String> {
    let store = &app.store;
    let _operation = app
        .worktree_operations
        .lock()
        .map_err(|_| "Worktree operations are unavailable.")?;
    let id = format!("wt-{}", input.request_id);
    let target = worktree_dir(&store.project_root, &id)?;
    let project_path = {
        let state = store
            .state
            .lock()
            .map_err(|_| "Workspace state is unavailable.")?;
        let project = state
            .projects
            .iter()
            .find(|project| project.id == input.project_id)
            .ok_or("Local project was not found.")?;
        if let Some(checkout) = project.checkouts.iter().find(|checkout| checkout.id == id) {
            let scoped = events::scoped(app);
            let mut snapshot = state.snapshot_for(!scoped);
            let first = state
                .session(checkout.initial_session_id)
                .map(|session| session.id)
                .or_else(|| {
                    state
                        .sessions
                        .iter()
                        .find(|session| session.checkout_id.as_deref() == Some(&id))
                        .map(|session| session.id)
                });
            snapshot.workspace.active_session_id = first;
            if !scoped {
                snapshot.active_session = first.and_then(|id| state.session_view(id));
            }
            return Ok(snapshot);
        }
        if project.checkouts.len() >= MAX_PROJECT_CHECKOUTS {
            return Err(format!(
                "At most {MAX_PROJECT_CHECKOUTS} worktrees may be registered for one project."
            ));
        }
        PathBuf::from(&project.path)
    };
    let parent = target.parent().ok_or("Worktree directory has no parent.")?;
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let target = worktree_dir(&store.project_root, &id)?;
    let relative = git(&project_path, ["rev-parse", "--show-prefix"])?;
    let relative = relative.trim_end_matches(['\r', '\n', '/']);
    let relative_cwd = if relative.is_empty() { "." } else { relative }.to_owned();
    let branch = format!("daily/{id}");
    if target.exists() {
        // Reconcile a retry after Git finished but the sidecar died before persisting.
        let linked = target.join(".git").is_file()
            && git_common_dir(&target)? == git_common_dir(&project_path)?
            && git(&target, ["symbolic-ref", "--short", "HEAD"])?.trim() == branch;
        if !linked {
            return Err("The worktree directory already exists for a different checkout.".into());
        }
    } else {
        git(
            &project_path,
            [
                OsStr::new("worktree"),
                OsStr::new("add"),
                OsStr::new("-b"),
                OsStr::new(&branch),
                OsStr::new("--"),
                target.as_os_str(),
                OsStr::new("HEAD"),
            ],
        )?;
    }

    let result = events::mutate_state(app, store, |state| {
        let project_index = state
            .projects
            .iter()
            .position(|p| p.id == input.project_id && Path::new(&p.path) == project_path)
            .ok_or("The project changed while the worktree was being created.")?;
        let session_id = state
            .create_scoped_workspace_node(
                state.root_id,
                WorkspaceNodeKind::Session,
                "Worktree 会话",
                Some(input.project_id.clone()),
                None,
            )?
            .ok_or("Could not create a worktree session.")?;
        state.projects[project_index]
            .checkouts
            .push(ProjectCheckout {
                id: id.clone(),
                branch: branch.clone(),
                relative_cwd,
                initial_session_id: session_id,
            });
        state.bind_checkout(session_id, id.clone())
    });
    if let Err(error) = &result {
        // Event delivery can fail after persistence. Only clean up an uncommitted checkout.
        let uncommitted = store.state.lock().is_ok_and(|state| {
            state
                .projects
                .iter()
                .all(|p| p.checkouts.iter().all(|checkout| checkout.id != id))
        });
        if uncommitted {
            git(
                &project_path,
                [
                    OsStr::new("worktree"),
                    OsStr::new("remove"),
                    OsStr::new("--"),
                    target.as_os_str(),
                ],
            )
            .and_then(|_| git(&project_path, ["branch", "-d", "--", &branch]))
            .map_err(|cleanup| format!("{error} Worktree cleanup also failed: {cleanup}"))?;
        }
    }
    result
}

fn git_common_dir(directory: &Path) -> Result<PathBuf, String> {
    let path = git(directory, ["rev-parse", "--git-common-dir"])?;
    directory
        .join(path.trim_end_matches(['\r', '\n']))
        .canonicalize()
        .map_err(|error| format!("Could not resolve the Git common directory: {error}"))
}

fn git<I, S>(cwd: &Path, args: I) -> Result<String, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .map_err(|error| format!("Could not start Git: {error}"))?;
    if !output.status.success() {
        let detail: String = String::from_utf8_lossy(&output.stderr)
            .trim()
            .chars()
            .take(1200)
            .collect();
        return Err(format!("Git could not prepare the worktree: {detail}"));
    }
    String::from_utf8(output.stdout).map_err(|_| "Git returned an invalid path.".into())
}
