//! Persistent Query History (SQLite FTS5, `P2-10`), append-only SQL Audit Log
//! (`P2-11`), Bookmarks (`P2-14`), and Attached SQL Folders (`P2-13`).

use crate::migrations::{Migration, run_migrations};
use crate::permissions::{default_data_dir, ensure_secure_dir, ensure_secure_file};
use parking_lot::Mutex;
use rudmes_core::{AppError, DataSourceId, Result, redact_secrets};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const HISTORY_MIGRATIONS: &[Migration] = &[Migration {
    version: 1,
    name: "create_history_audit_bookmarks_folders",
    sql: "
            CREATE TABLE IF NOT EXISTS query_history (
                id               INTEGER PRIMARY KEY AUTOINCREMENT,
                data_source_id   TEXT NOT NULL,
                data_source_name TEXT NOT NULL,
                sql_text         TEXT NOT NULL,
                status           TEXT NOT NULL,
                duration_ms      REAL NOT NULL,
                row_count        INTEGER,
                error_message    TEXT,
                executed_at      TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
            );
            CREATE INDEX IF NOT EXISTS idx_qh_time ON query_history (executed_at DESC);

            CREATE VIRTUAL TABLE IF NOT EXISTS history_fts USING fts5(
                history_id UNINDEXED,
                data_source_id UNINDEXED,
                sql_text,
                tokenize = 'unicode61 remove_diacritics 2'
            );

            CREATE TABLE IF NOT EXISTS sql_audit_log (
                id               INTEGER PRIMARY KEY AUTOINCREMENT,
                data_source_id   TEXT NOT NULL,
                data_source_name TEXT NOT NULL,
                sql_text         TEXT NOT NULL,
                status           TEXT NOT NULL,
                duration_ms      REAL NOT NULL,
                executed_at      TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
            );

            CREATE TABLE IF NOT EXISTS bookmarks (
                id             INTEGER PRIMARY KEY AUTOINCREMENT,
                label          TEXT NOT NULL,
                target_kind    TEXT NOT NULL,
                data_source_id TEXT,
                target         TEXT NOT NULL,
                line_number    INTEGER,
                created_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
            );

            CREATE TABLE IF NOT EXISTS attached_folders (
                path     TEXT PRIMARY KEY,
                label    TEXT NOT NULL,
                added_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
            );
        ",
}];

/// Single entry in the searchable persistent Query History (`Cmd+Alt+E`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: i64,
    pub data_source_id: String,
    pub data_source_name: String,
    pub sql_text: String,
    pub status: String,
    pub duration_ms: f64,
    pub row_count: Option<i64>,
    pub error_message: Option<String>,
    pub executed_at: String,
}

/// Append-only SQL audit log record (`ShowSQLLog`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditLogEntry {
    pub id: i64,
    pub data_source_id: String,
    pub data_source_name: String,
    pub sql_text: String,
    pub status: String,
    pub duration_ms: f64,
    pub executed_at: String,
}

/// Bookmark pointing to a table, local `.sql` file, or specific SQL line (`Cmd+F3`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bookmark {
    pub id: i64,
    pub label: String,
    pub target_kind: String,
    pub data_source_id: Option<String>,
    pub target: String,
    pub line_number: Option<u32>,
    pub created_at: String,
}

/// Attached local SQL script folder shown in the Files panel (`AttachDirectory`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachedFolder {
    pub path: String,
    pub label: String,
    pub added_at: String,
}

/// Scrubs single-quoted string literals and numeric literals from SQL text
/// before persisting history on data sources with `disable_literal_history = true`.
#[must_use]
pub fn scrub_sql_literals(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        // Preserve comments as-is (redacted separately).
        if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            let start = i;
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            out.push_str(&sql[start..i]);
            continue;
        }
        // Replace `'...'` literal with `'?'`.
        if b == b'\'' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push_str("'?'");
            continue;
        }
        // Replace standalone numeric literals with `?`.
        if b.is_ascii_digit()
            && (i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_'))
        {
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            out.push('?');
            continue;
        }
        let ch = sql[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    redact_secrets(&out)
}

/// Thread-safe handle to `~/.local/share/rudmes/history.db`.
#[derive(Clone)]
pub struct HistoryStore {
    conn: Arc<Mutex<Connection>>,
    path: Option<PathBuf>,
}

impl std::fmt::Debug for HistoryStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HistoryStore")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// Borrowed execution record passed to [`HistoryStore::record_execution`].
#[derive(Debug, Clone, Copy)]
pub struct ExecutionLogRecord<'a> {
    pub ds_id: DataSourceId,
    pub ds_name: &'a str,
    pub raw_sql: &'a str,
    pub scrub_literals: bool,
    pub status: &'a str,
    pub duration_ms: f64,
    pub row_count: Option<i64>,
    pub error_message: Option<&'a str>,
}

impl HistoryStore {
    /// Opens (or creates) `~/.local/share/rudmes/history.db`.
    pub fn open_default() -> Result<Self> {
        let dir = default_data_dir()?;
        ensure_secure_dir(&dir)?;
        Self::open(&dir.join("history.db"))
    }

    /// Opens (or creates) `history.db` at `path` with WAL mode & `0600` perms.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            ensure_secure_dir(parent)?;
        }
        let mut conn = Connection::open(path).map_err(|e| {
            AppError::storage(format!("Failed to open history.db: {e}")).with_source(e)
        })?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;",
        )
        .map_err(|e| {
            AppError::storage(format!("Failed to configure history.db: {e}")).with_source(e)
        })?;
        run_migrations(&mut conn, Some(path), HISTORY_MIGRATIONS)?;
        ensure_secure_file(path)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            path: Some(path.to_path_buf()),
        })
    }

    /// Opens an ephemeral in-memory history database for headless tests.
    pub fn open_in_memory() -> Result<Self> {
        let mut conn = Connection::open_in_memory()
            .map_err(|e| AppError::storage(format!("Failed to open in-memory history: {e}")))?;
        run_migrations(&mut conn, None, HISTORY_MIGRATIONS)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            path: None,
        })
    }

    /// Records a query execution in both `query_history` (FTS5) and `sql_audit_log`.
    pub fn record_execution(&self, record: &ExecutionLogRecord<'_>) -> Result<i64> {
        let ExecutionLogRecord {
            ds_id,
            ds_name,
            raw_sql,
            scrub_literals,
            status,
            duration_ms,
            row_count,
            error_message,
        } = *record;
        let sanitized_sql = if scrub_literals {
            scrub_sql_literals(raw_sql)
        } else {
            redact_secrets(raw_sql)
        };
        let sanitized_err = error_message.map(redact_secrets);
        let ds_s = ds_id.to_string();

        let mut conn = self.conn.lock();
        let tx = conn
            .transaction()
            .map_err(|e| AppError::storage(format!("history tx failed: {e}")))?;
        tx.execute(
            "INSERT INTO query_history (
                 data_source_id, data_source_name, sql_text, status,
                 duration_ms, row_count, error_message
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                ds_s,
                ds_name,
                sanitized_sql,
                status,
                duration_ms,
                row_count,
                sanitized_err
            ],
        )
        .map_err(|e| AppError::storage(format!("insert history failed: {e}")))?;
        let id = tx.last_insert_rowid();

        tx.execute(
            "INSERT INTO history_fts (history_id, data_source_id, sql_text)
             VALUES (?1, ?2, ?3)",
            params![id, ds_s, sanitized_sql],
        )
        .map_err(|e| AppError::storage(format!("insert history_fts failed: {e}")))?;

        tx.execute(
            "INSERT INTO sql_audit_log (
                 data_source_id, data_source_name, sql_text, status, duration_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![ds_s, ds_name, sanitized_sql, status, duration_ms],
        )
        .map_err(|e| AppError::storage(format!("insert audit log failed: {e}")))?;

        tx.commit()
            .map_err(|e| AppError::storage(format!("commit history failed: {e}")))?;
        Ok(id)
    }

    /// Searches query history via SQLite FTS5 (< 5 ms), optionally filtered by status or DS.
    pub fn search_history(
        &self,
        query: &str,
        status_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<HistoryEntry>> {
        let trimmed = query.trim();
        let conn = self.conn.lock();
        if trimmed.is_empty() {
            let mut stmt = conn
                .prepare(
                    "SELECT id, data_source_id, data_source_name, sql_text, status,
                            duration_ms, row_count, error_message, executed_at
                     FROM query_history
                     WHERE (?1 IS NULL OR status = ?1)
                     ORDER BY id DESC
                     LIMIT ?2",
                )
                .map_err(|e| AppError::storage(format!("prepare history query: {e}")))?;
            let rows = stmt
                .query_map(params![status_filter, limit as i64], read_history_row)
                .map_err(|e| AppError::storage(format!("query history: {e}")))?;
            return rows
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|e| AppError::storage(format!("read history row: {e}")));
        }

        let fts_q = build_fts_query(trimmed);
        let mut stmt = conn
            .prepare(
                "SELECT h.id, h.data_source_id, h.data_source_name, h.sql_text, h.status,
                        h.duration_ms, h.row_count, h.error_message, h.executed_at
                 FROM history_fts f
                 JOIN query_history h ON h.id = f.history_id
                 WHERE history_fts MATCH ?1
                   AND (?2 IS NULL OR h.status = ?2)
                 ORDER BY h.id DESC
                 LIMIT ?3",
            )
            .map_err(|e| AppError::storage(format!("prepare fts history: {e}")))?;
        let rows = stmt
            .query_map(
                params![fts_q, status_filter, limit as i64],
                read_history_row,
            )
            .map_err(|e| AppError::storage(format!("query fts history: {e}")))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| AppError::storage(format!("read fts history row: {e}")))
    }

    /// Reads the newest entries from the append-only SQL audit log.
    pub fn list_audit_log(&self, limit: usize) -> Result<Vec<AuditLogEntry>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, data_source_id, data_source_name, sql_text, status, duration_ms, executed_at
                 FROM sql_audit_log ORDER BY id DESC LIMIT ?1",
            )
            .map_err(|e| AppError::storage(format!("prepare audit log: {e}")))?;
        let rows = stmt
            .query_map(params![limit as i64], |r| {
                Ok(AuditLogEntry {
                    id: r.get(0)?,
                    data_source_id: r.get(1)?,
                    data_source_name: r.get(2)?,
                    sql_text: r.get(3)?,
                    status: r.get(4)?,
                    duration_ms: r.get(5)?,
                    executed_at: r.get(6)?,
                })
            })
            .map_err(|e| AppError::storage(format!("query audit log: {e}")))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| AppError::storage(format!("read audit log row: {e}")))
    }

    /// Adds a bookmark (`Cmd+F3`).
    pub fn add_bookmark(
        &self,
        label: &str,
        target_kind: &str,
        data_source_id: Option<&str>,
        target: &str,
        line_number: Option<u32>,
    ) -> Result<i64> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO bookmarks (label, target_kind, data_source_id, target, line_number)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                label,
                target_kind,
                data_source_id,
                target,
                line_number.map(i64::from)
            ],
        )
        .map_err(|e| AppError::storage(format!("add bookmark failed: {e}")))?;
        Ok(conn.last_insert_rowid())
    }

    /// Lists saved bookmarks.
    pub fn list_bookmarks(&self) -> Result<Vec<Bookmark>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, label, target_kind, data_source_id, target, line_number, created_at
                 FROM bookmarks ORDER BY id DESC",
            )
            .map_err(|e| AppError::storage(format!("prepare bookmarks: {e}")))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(Bookmark {
                    id: r.get(0)?,
                    label: r.get(1)?,
                    target_kind: r.get(2)?,
                    data_source_id: r.get(3)?,
                    target: r.get(4)?,
                    line_number: r.get::<_, Option<i64>>(5)?.map(|v| v as u32),
                    created_at: r.get(6)?,
                })
            })
            .map_err(|e| AppError::storage(format!("query bookmarks: {e}")))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| AppError::storage(format!("read bookmark row: {e}")))
    }

    /// Removes a bookmark by ID.
    pub fn delete_bookmark(&self, id: i64) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM bookmarks WHERE id = ?1", params![id])
            .map_err(|e| AppError::storage(format!("delete bookmark failed: {e}")))?;
        Ok(())
    }

    /// Attaches a local SQL directory to the Files panel (`AttachDirectory`).
    pub fn attach_folder(&self, path: &str, label: &str) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO attached_folders (path, label)
             VALUES (?1, ?2)
             ON CONFLICT(path) DO UPDATE SET label = excluded.label",
            params![path, label],
        )
        .map_err(|e| AppError::storage(format!("attach folder failed: {e}")))?;
        Ok(())
    }

    /// Detaches a local directory (`DetachDirectory`).
    pub fn detach_folder(&self, path: &str) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "DELETE FROM attached_folders WHERE path = ?1",
            params![path],
        )
        .map_err(|e| AppError::storage(format!("detach folder failed: {e}")))?;
        Ok(())
    }

    /// Lists attached local SQL folders.
    pub fn list_attached_folders(&self) -> Result<Vec<AttachedFolder>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare("SELECT path, label, added_at FROM attached_folders ORDER BY label, path")
            .map_err(|e| AppError::storage(format!("prepare attached_folders: {e}")))?;
        let rows = stmt
            .query_map([], |r| {
                Ok(AttachedFolder {
                    path: r.get(0)?,
                    label: r.get(1)?,
                    added_at: r.get(2)?,
                })
            })
            .map_err(|e| AppError::storage(format!("query attached_folders: {e}")))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| AppError::storage(format!("read folder row: {e}")))
    }

    /// Checkpoints WAL on graceful shutdown.
    pub fn checkpoint_wal(&self) -> Result<()> {
        if self.path.is_none() {
            return Ok(());
        }
        let conn = self.conn.lock();
        conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);")
            .map_err(|e| AppError::storage(format!("history WAL checkpoint failed: {e}")))?;
        Ok(())
    }
}

fn read_history_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<HistoryEntry> {
    Ok(HistoryEntry {
        id: r.get(0)?,
        data_source_id: r.get(1)?,
        data_source_name: r.get(2)?,
        sql_text: r.get(3)?,
        status: r.get(4)?,
        duration_ms: r.get(5)?,
        row_count: r.get(6)?,
        error_message: r.get(7)?,
        executed_at: r.get(8)?,
    })
}

fn build_fts_query(raw: &str) -> String {
    let tokens: Vec<String> = raw
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|t| !t.is_empty())
        .map(|t| format!("\"{t}\"*"))
        .collect();
    if tokens.is_empty() {
        format!("\"{}\"*", raw.replace('"', ""))
    } else {
        tokens.join(" AND ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_scrubber_masks_strings_and_numbers() {
        let raw = "SELECT * FROM users WHERE email = 'alice@corp.com' AND age >= 30";
        let scrubbed = scrub_sql_literals(raw);
        assert!(!scrubbed.contains("alice@corp.com"));
        assert!(!scrubbed.contains("30"));
        assert!(scrubbed.contains("'?'"));
        assert!(scrubbed.contains(">= ?"));
    }

    #[test]
    fn history_fts5_audit_bookmarks_and_folders_round_trip() {
        let store = HistoryStore::open_in_memory().unwrap();
        let ds_id = DataSourceId::new();

        store
            .record_execution(&ExecutionLogRecord {
                ds_id,
                ds_name: "prod-pg",
                raw_sql: "SELECT * FROM invoices WHERE customer = 'secret-corp'",
                scrub_literals: true,
                status: "ok",
                duration_ms: 12.4,
                row_count: Some(42),
                error_message: None,
            })
            .unwrap();

        let hits = store.search_history("invoices", Some("ok"), 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(!hits[0].sql_text.contains("secret-corp"));

        let audits = store.list_audit_log(10).unwrap();
        assert_eq!(audits.len(), 1);

        let bm_id = store
            .add_bookmark(
                "Invoices query",
                "sql_line",
                Some(&ds_id.to_string()),
                "console-1",
                Some(1),
            )
            .unwrap();
        assert_eq!(store.list_bookmarks().unwrap().len(), 1);
        store.delete_bookmark(bm_id).unwrap();
        assert!(store.list_bookmarks().unwrap().is_empty());

        store.attach_folder("/tmp/sqls", "sqls").unwrap();
        assert_eq!(store.list_attached_folders().unwrap().len(), 1);
        store.detach_folder("/tmp/sqls").unwrap();
        assert!(store.list_attached_folders().unwrap().is_empty());
    }
}
