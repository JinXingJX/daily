//! Canonical SQLite bootstrap helpers for workspace and user databases.
//!
//! Enforces sandboxed path checks (`.sqlite3`, `-wal`, `-shm`), WAL mode,
//! foreign-key enforcement, busy timeouts, owner-only permissions for user DBs,
//! and transactional one-time migration from legacy monolithic databases.

use crate::fs_utils::restrict_to_owner;
use crate::fs_utils::sandbox::resolve_sandboxed_path;
use crate::util::user_daily_dir;
use rusqlite::{params, Connection};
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

/// Runs `copy` once inside a transaction if `PRAGMA user_version == 0` and
/// `relative_legacy_path` exists under `root`, attaching it as `legacy` before
/// beginning the transaction and detaching it afterwards.
pub(crate) fn migrate_from_legacy_sqlite(
    conn: &mut Connection,
    root: &Path,
    relative_legacy_path: &str,
    target_version: i64,
    label: &str,
    copy: impl FnOnce(&Connection) -> Result<(), String>,
) -> Result<(), String> {
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|error| format!("{label}: {error}"))?;
    if version > target_version {
        return Err(format!(
            "{label} database was created by a newer Daily version."
        ));
    }
    if version == target_version {
        return Ok(());
    }

    let legacy_path = resolve_sandboxed_path(root, relative_legacy_path)?;
    resolve_sandboxed_path(root, &format!("{relative_legacy_path}-wal"))?;
    resolve_sandboxed_path(root, &format!("{relative_legacy_path}-shm"))?;
    if legacy_path.is_file() {
        conn.execute(
            "ATTACH DATABASE ?1 AS legacy",
            [legacy_path.to_string_lossy().as_ref()],
        )
        .map_err(|error| format!("{label}: failed to attach legacy database: {error}"))?;
        let tx_result = (|| -> Result<(), String> {
            let tx = conn
                .transaction()
                .map_err(|error| format!("{label}: {error}"))?;
            copy(&tx)?;
            tx.pragma_update(None, "user_version", target_version)
                .map_err(|error| format!("{label}: {error}"))?;
            tx.commit().map_err(|error| format!("{label}: {error}"))?;
            Ok(())
        })();
        let detach_result = conn
            .execute("DETACH DATABASE legacy", [])
            .map_err(|error| format!("{label}: failed to detach legacy database: {error}"));
        tx_result?;
        detach_result?;
        return Ok(());
    }

    conn.pragma_update(None, "user_version", target_version)
        .map_err(|error| format!("{label}: {error}"))?;
    Ok(())
}

pub(crate) fn legacy_table_exists(db: &Connection, table: &str) -> Result<bool, String> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM legacy.sqlite_master WHERE type='table' AND name=?)",
        [table],
        |row| row.get(0),
    )
    .map_err(|error| error.to_string())
}

pub(crate) fn legacy_column_exists(
    db: &Connection,
    table: &str,
    column: &str,
) -> Result<bool, String> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1, 'legacy') WHERE name=?2)",
        params![table, column],
        |row| row.get(0),
    )
    .map_err(|error| error.to_string())
}
