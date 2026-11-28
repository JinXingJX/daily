use crate::fs_utils::sandbox::resolve_sandboxed_path;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::Path;

/// A desktop process holds this guard for the lifetime of an open workspace.
pub struct WorkspaceWriteLock {
    _file: File,
}

impl WorkspaceWriteLock {
    pub fn acquire(root: &Path) -> Result<Self, String> {
        Self::acquire_at(root, ".daily/workspace.lock")
    }

    pub fn acquire_terminal(root: &Path) -> Result<Self, String> {
        Self::acquire_at(root, ".daily/terminal.lock")
    }

    fn acquire_at(root: &Path, relative: &str) -> Result<Self, String> {
        let root = root.canonicalize().map_err(|error| {
            format!(
                "Failed to resolve workspace directory {}: {error}",
                root.display()
            )
        })?;
        if !root.is_dir() {
            return Err(format!(
                "Workspace path is not a directory: {}",
                root.display()
            ));
        }
        let path = resolve_sandboxed_path(&root, relative)?;
        let parent = path
            .parent()
            .ok_or("Workspace lock has no parent directory")?;
        fs::create_dir_all(parent)
            .map_err(|error| format!("Failed to create workspace state directory: {error}"))?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|error| format!("Failed to open workspace lock: {error}"))?;
        file.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => format!(
                "This workspace is already open in another Daily process: {}",
                root.display()
            ),
            TryLockError::Error(error) => format!("Failed to lock workspace: {error}"),
        })?;
        Ok(Self { _file: file })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exclusive_lock_is_released_when_workspace_closes() {
        let root = std::env::temp_dir().join(format!(
            "daily-workspace-lock-{}",
            crate::util::unique_stamp()
        ));
        fs::create_dir(&root).unwrap();
        let first = WorkspaceWriteLock::acquire(&root).unwrap();
        assert!(WorkspaceWriteLock::acquire(&root.join(".")).is_err());
        drop(first);
        drop(WorkspaceWriteLock::acquire(&root).unwrap());
        fs::remove_dir_all(root).unwrap();
    }
}
