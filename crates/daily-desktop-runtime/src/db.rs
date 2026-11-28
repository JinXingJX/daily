//! Canonical SQLite bootstrap helpers for workspace and user databases.
//!
//! Enforces sandboxed path checks (`.sqlite3`, `-wal`, `-shm`), WAL mode,
//! foreign-key enforcement, busy timeouts, and owner-only permissions for user DBs.

use crate::fs_utils::restrict_to_owner;
use crate::fs_utils::sandbox::resolve_sandboxed_path;
use crate::util::user_daily_dir;
use rusqlite::Connection;
use std::path::Path;
use std::time::Duration;

const DEFAULT_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) fn open_workspace_sqlite(
    root: &Path,
    relative_db_path: &str,
    synchronous_full: bool,
) -> Result<Connection, String> {
    let path = resolve_sandboxed_path(root, relative_db_path)?;
    resolve_sandboxed_path(root, &format!("{relative_db_path}-wal"))?;
    resolve_sandboxed_path(root, &format!("{relative_db_path}-shm"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let connection = Connection::open(&path).map_err(|error| error.to_string())?;
    connection
        .busy_timeout(DEFAULT_BUSY_TIMEOUT)
        .map_err(|error| error.to_string())?;
    let pragmas = if synchronous_full {
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;"
    } else {
        "PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;"
    };
    connection
        .execute_batch(pragmas)
        .map_err(|error| error.to_string())?;
    Ok(connection)
}

pub(crate) fn open_user_sqlite(file_name: &str) -> Result<Connection, String> {
    let dir = user_daily_dir()?;
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    restrict_to_owner(&dir);
    let path = dir.join(file_name);
    let connection = Connection::open(&path).map_err(|error| error.to_string())?;
    restrict_to_owner(&path);
    connection
        .busy_timeout(DEFAULT_BUSY_TIMEOUT)
        .map_err(|error| error.to_string())?;
    connection
        .execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")
        .map_err(|error| error.to_string())?;
    Ok(connection)
}
