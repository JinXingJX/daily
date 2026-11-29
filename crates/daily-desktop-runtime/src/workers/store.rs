//! Dedicated SQLite store for worker threads, messages, outbox, questions, and router inbox.

use crate::db::{
    legacy_column_exists, legacy_table_exists, migrate_from_legacy_sqlite, open_workspace_sqlite,
};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

const LEGACY_TASKS_DB: &str = ".daily/tasks.sqlite3";
const WORKER_DB_PATH: &str = ".daily/workers.sqlite3";
const SCHEMA_VERSION: i64 = 1;

pub(crate) struct WorkerStore {
    conn: Mutex<Connection>,
}

impl WorkerStore {
    pub(crate) fn open(root: &Path) -> Result<Self, String> {
        let mut connection = open_workspace_sqlite(root, WORKER_DB_PATH, true)?;
        connection
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS worker_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS worker_requests (
               owner TEXT NOT NULL, key TEXT NOT NULL, request TEXT NOT NULL,
               session TEXT NOT NULL, task TEXT NOT NULL, PRIMARY KEY(owner,key)
             );
             CREATE TABLE IF NOT EXISTS worker_outbox (
               cursor INTEGER PRIMARY KEY, task TEXT NOT NULL, parent INTEGER NOT NULL,
               status TEXT NOT NULL, body TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS router_inbox (
               cursor INTEGER PRIMARY KEY AUTOINCREMENT, session INTEGER NOT NULL, source TEXT NOT NULL,
               payload TEXT NOT NULL, receipt INTEGER, consumed INTEGER NOT NULL DEFAULT 0,
               UNIQUE(session,source)
             );
             CREATE INDEX IF NOT EXISTS router_inbox_pending ON router_inbox(consumed, session, cursor);
             CREATE TABLE IF NOT EXISTS worker_manual_threads (session TEXT PRIMARY KEY);
             CREATE TABLE IF NOT EXISTS worker_runtime (owner TEXT PRIMARY KEY, config TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS worker_threads (
               session TEXT PRIMARY KEY, owner TEXT NOT NULL, role TEXT NOT NULL, scope TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS worker_objects ON worker_threads(owner,role,scope);
             CREATE TABLE IF NOT EXISTS worker_view_threads (
               session TEXT PRIMARY KEY, owner TEXT NOT NULL, object TEXT NOT NULL, source INTEGER NOT NULL,
               UNIQUE(owner,object,source)
             );
             CREATE TABLE IF NOT EXISTS worker_messages (
               task TEXT PRIMARY KEY, session TEXT NOT NULL, parent INTEGER, origin_turn INTEGER
             );
             CREATE INDEX IF NOT EXISTS worker_parents ON worker_messages(parent,session);
             CREATE TABLE IF NOT EXISTS worker_agent_turns (
               session INTEGER NOT NULL, turn INTEGER NOT NULL, message INTEGER NOT NULL UNIQUE,
               PRIMARY KEY(session,turn)
             );
             CREATE TABLE IF NOT EXISTS worker_questions (
               id TEXT PRIMARY KEY, session INTEGER NOT NULL, turn INTEGER NOT NULL,
               question TEXT NOT NULL, provider_call TEXT NOT NULL, answer TEXT,
               delivered INTEGER NOT NULL DEFAULT 0
             );
             CREATE INDEX IF NOT EXISTS worker_question_turn ON worker_questions(session,turn);",
            )
            .map_err(err)?;

        migrate_from_legacy_sqlite(
            &mut connection,
            root,
            LEGACY_TASKS_DB,
            SCHEMA_VERSION,
            "Worker storage",
            |tx| {
                copy_if_exists(
                    tx,
                    "worker_requests",
                    "INSERT OR IGNORE INTO main.worker_requests(owner,key,request,session,task)
                     SELECT owner,key,request,session,task FROM legacy.worker_requests",
                )?;
                copy_if_exists(
                    tx,
                    "worker_outbox",
                    "INSERT OR IGNORE INTO main.worker_outbox(cursor,task,parent,status,body)
                     SELECT cursor,task,parent,status,body FROM legacy.worker_outbox",
                )?;
                copy_if_exists(
                    tx,
                    "router_inbox",
                    "INSERT OR IGNORE INTO main.router_inbox(cursor,session,source,payload,receipt,consumed)
                     SELECT cursor,session,source,payload,receipt,consumed FROM legacy.router_inbox",
                )?;
                copy_if_exists(
                    tx,
                    "worker_manual_threads",
                    "INSERT OR IGNORE INTO main.worker_manual_threads(session)
                     SELECT session FROM legacy.worker_manual_threads",
                )?;
                copy_if_exists(
                    tx,
                    "worker_runtime",
                    "INSERT OR IGNORE INTO main.worker_runtime(owner,config)
                     SELECT owner,config FROM legacy.worker_runtime",
                )?;
                copy_if_exists(
                    tx,
                    "worker_threads",
                    "INSERT OR IGNORE INTO main.worker_threads(rowid,session,owner,role,scope)
                     SELECT rowid,session,owner,role,scope FROM legacy.worker_threads",
                )?;
                copy_if_exists(
                    tx,
                    "worker_view_threads",
                    "INSERT OR IGNORE INTO main.worker_view_threads(session,owner,object,source)
                     SELECT session,owner,object,source FROM legacy.worker_view_threads",
                )?;
                if legacy_table_exists(tx, "worker_messages")? {
                    let sql = if legacy_column_exists(tx, "worker_messages", "origin_turn")? {
                        "INSERT OR IGNORE INTO main.worker_messages(rowid,task,session,parent,origin_turn)
                         SELECT rowid,task,session,parent,origin_turn FROM legacy.worker_messages"
                    } else {
                        "INSERT OR IGNORE INTO main.worker_messages(rowid,task,session,parent,origin_turn)
                         SELECT rowid,task,session,parent,NULL FROM legacy.worker_messages"
                    };
                    tx.execute(sql, []).map_err(err)?;
                }
                copy_if_exists(
                    tx,
                    "worker_agent_turns",
                    "INSERT OR IGNORE INTO main.worker_agent_turns(session,turn,message)
                     SELECT session,turn,message FROM legacy.worker_agent_turns",
                )?;
                copy_if_exists(
                    tx,
                    "worker_questions",
                    "INSERT OR IGNORE INTO main.worker_questions(id,session,turn,question,provider_call,answer,delivered)
                     SELECT id,session,turn,question,provider_call,answer,delivered FROM legacy.worker_questions",
                )?;
                if legacy_table_exists(tx, "worker_outbox")?
                    && legacy_table_exists(tx, "task_events")?
                {
                    let seq: i64 = tx
                        .query_row(
                            "SELECT COALESCE(MAX(seq), 0) FROM legacy.task_events WHERE plugin_id=?",
                            [super::CUSTOM],
                            |row| row.get(0),
                        )
                        .map_err(err)?;
                    tx.execute(
                        "INSERT OR REPLACE INTO main.worker_meta(key, value) VALUES('task_event_cursor', ?)",
                        [seq.to_string()],
                    )
                    .map_err(err)?;
                }
                Ok(())
            },
        )?;

        Ok(Self {
            conn: Mutex::new(connection),
        })
    }

    pub(super) fn query<T>(
        &self,
        action: impl FnOnce(&Connection) -> Result<T, String>,
    ) -> Result<T, String> {
        let connection = self
            .conn
            .lock()
            .map_err(|_| "Worker storage is unavailable.")?;
        action(&connection)
    }

    pub(super) fn transaction<T>(
        &self,
        action: impl FnOnce(&Connection) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut connection = self
            .conn
            .lock()
            .map_err(|_| "Worker storage is unavailable.")?;
        let tx = connection.transaction().map_err(err)?;
        let result = action(&tx)?;
        tx.commit().map_err(err)?;
        Ok(result)
    }

    pub(crate) fn delegated_turns_for_parent(
        &self,
        parent: u64,
    ) -> Result<HashMap<(i64, i64), i64>, String> {
        self.query(|db| {
            let mut stmt = db
                .prepare(
                    "SELECT a.session, a.turn, COALESCE(m.origin_turn, 0)
                     FROM worker_agent_turns a
                     JOIN worker_messages m ON m.rowid=a.message
                     WHERE m.parent=?",
                )
                .map_err(err)?;
            let rows = stmt
                .query_map([parent as i64], |row| {
                    Ok((
                        (row.get::<_, i64>(0)?, row.get::<_, i64>(1)?),
                        row.get::<_, i64>(2)?,
                    ))
                })
                .map_err(err)?;
            rows.collect::<Result<HashMap<_, _>, _>>().map_err(err)
        })
    }

    pub(crate) fn task_for_agent_turn(
        &self,
        session: i64,
        turn: i64,
    ) -> Result<Option<String>, String> {
        self.query(|db| {
            db.query_row(
                "SELECT m.task
                 FROM worker_agent_turns a
                 JOIN worker_messages m ON m.rowid=a.message
                 WHERE a.session=? AND a.turn=?",
                params![session, turn],
                |row| row.get(0),
            )
            .optional()
            .map_err(err)
        })
    }

    pub(crate) fn has_task_for_parent(&self, task_id: &str, parent: u64) -> Result<bool, String> {
        self.query(|db| {
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM worker_messages WHERE task=? AND parent=?)",
                params![task_id, parent as i64],
                |row| row.get(0),
            )
            .map_err(err)
        })
    }

    pub(crate) fn mark_questions_delivered(&self, session: u64) -> Result<(), String> {
        self.transaction(|db| {
            db.execute(
                "UPDATE worker_questions SET delivered=1 WHERE session=? AND delivered=0",
                [session as i64],
            )
            .map(|_| ())
            .map_err(err)
        })
    }
}

fn copy_if_exists(db: &Connection, table: &str, sql: &str) -> Result<(), String> {
    if legacy_table_exists(db, table)? {
        db.execute(sql, []).map_err(err)?;
    }
    Ok(())
}

fn err(error: impl std::fmt::Display) -> String {
    format!("Worker storage: {error}")
}
