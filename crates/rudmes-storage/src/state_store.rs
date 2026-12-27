//! Thread-safe wrapper around `state.db` (SQLite WAL mode).

use crate::migrations::{STATE_MIGRATIONS, run_migrations};
use crate::permissions::{default_data_dir, ensure_secure_dir, ensure_secure_file};
use parking_lot::Mutex;
use rudmes_core::{AppError, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const DEFAULT_WORKSPACE_ID: &str = "default";

/// Persisted main window geometry and state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowState {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            x: 120.0,
            y: 80.0,
            width: 1360.0,
            height: 860.0,
            maximized: false,
        }
    }
}

/// Entry in the recent files list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentFile {
    pub path: String,
    pub kind: String,
    pub last_opened_at: String,
}

/// Saved SQL console draft buffer for crash-safe recovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftRecord {
    pub tab_id: String,
    pub title: String,
    pub content: String,
    pub data_source_id: Option<String>,
    pub updated_at: String,
}

/// Local SQLite WAL persistence store for workspace & app state.
#[derive(Clone)]
pub struct StateStore {
    conn: Arc<Mutex<Connection>>,
    path: Option<PathBuf>,
}

impl std::fmt::Debug for StateStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StateStore")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl StateStore {
    /// Opens (or creates) `~/.local/share/rudmes/state.db`.
    pub fn open_default() -> Result<Self> {
        let dir = default_data_dir()?;
        ensure_secure_dir(&dir)?;
        Self::open(&dir.join("state.db"))
    }

    /// Opens (or creates) `state.db` at the given path with WAL & `0600` permissions.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            ensure_secure_dir(parent)?;
        }
        let mut conn = Connection::open(path).map_err(|e| {
            AppError::storage(format!(
                "Failed to open state database {}: {e}",
                path.display()
            ))
            .with_source(e)
        })?;
        configure_connection(&conn)?;
        run_migrations(&mut conn, Some(path), STATE_MIGRATIONS)?;

        // Enforce 0600 on the DB and any WAL/SHM sidecar files.
        ensure_secure_file(path)?;
        ensure_wal_sidecar_permissions(path);

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            path: Some(path.to_path_buf()),
        })
    }

    /// Opens an ephemeral in-memory database (useful for headless tests).
    pub fn open_in_memory() -> Result<Self> {
        let mut conn = Connection::open_in_memory().map_err(|e| {
            AppError::storage(format!("Failed to open in-memory state database: {e}"))
                .with_source(e)
        })?;
        run_migrations(&mut conn, None, STATE_MIGRATIONS)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            path: None,
        })
    }

    /// Path to the backing SQLite file, if file-backed.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Returns the currently applied schema migration version.
    pub fn schema_version(&self) -> Result<i64> {
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )
        .map_err(|e| {
            AppError::storage(format!("Failed to read schema version: {e}")).with_source(e)
        })
    }

    /// Stores a JSON-serializable setting value under `key`.
    pub fn set_setting<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        let json = serde_json::to_string(value).map_err(|e| {
            AppError::storage(format!("Failed to serialize setting '{key}': {e}")).with_source(e)
        })?;
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO app_settings (key, value_json, updated_at)
             VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
             ON CONFLICT(key) DO UPDATE SET
                 value_json = excluded.value_json,
                 updated_at = excluded.updated_at",
            params![key, json],
        )
        .map_err(|e| {
            AppError::storage(format!("Failed to save setting '{key}': {e}")).with_source(e)
        })?;
        Ok(())
    }

    /// Loads a JSON-serialized setting value for `key`, or `None` if absent.
    pub fn get_setting<T: for<'de> Deserialize<'de>>(&self, key: &str) -> Result<Option<T>> {
        let conn = self.conn.lock();
        let raw: Option<String> = conn
            .query_row(
                "SELECT value_json FROM app_settings WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| {
                AppError::storage(format!("Failed to load setting '{key}': {e}")).with_source(e)
            })?;
        match raw {
            Some(s) => serde_json::from_str(&s).map(Some).map_err(|e| {
                AppError::storage(format!("Failed to deserialize setting '{key}': {e}"))
                    .with_source(e)
            }),
            None => Ok(None),
        }
    }

    /// Persists window geometry for the default workspace.
    pub fn save_window_state(&self, state: &WindowState) -> Result<()> {
        let json = serde_json::to_string(state).map_err(|e| {
            AppError::storage(format!("Failed to serialize window state: {e}")).with_source(e)
        })?;
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO workspace_state (id, window_json, updated_at)
             VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
             ON CONFLICT(id) DO UPDATE SET
                 window_json = excluded.window_json,
                 updated_at  = excluded.updated_at",
            params![DEFAULT_WORKSPACE_ID, json],
        )
        .map_err(|e| {
            AppError::storage(format!("Failed to save window state: {e}")).with_source(e)
        })?;
        Ok(())
    }

    /// Loads persisted window geometry, if any.
    pub fn load_window_state(&self) -> Result<Option<WindowState>> {
        let conn = self.conn.lock();
        let raw: Option<Option<String>> = conn
            .query_row(
                "SELECT window_json FROM workspace_state WHERE id = ?1",
                params![DEFAULT_WORKSPACE_ID],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| {
                AppError::storage(format!("Failed to load window state: {e}")).with_source(e)
            })?;
        match raw.flatten() {
            Some(s) => serde_json::from_str(&s).map(Some).map_err(|e| {
                AppError::storage(format!("Failed to parse window state: {e}")).with_source(e)
            }),
            None => Ok(None),
        }
    }

    /// Saves serialized dock layout JSON for the default workspace.
    pub fn save_layout_json(&self, layout_json: &str) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO workspace_state (id, layout_json, updated_at)
             VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
             ON CONFLICT(id) DO UPDATE SET
                 layout_json = excluded.layout_json,
                 updated_at  = excluded.updated_at",
            params![DEFAULT_WORKSPACE_ID, layout_json],
        )
        .map_err(|e| {
            AppError::storage(format!("Failed to save workspace layout: {e}")).with_source(e)
        })?;
        Ok(())
    }

    /// Loads saved dock layout JSON, if any.
    pub fn load_layout_json(&self) -> Result<Option<String>> {
        let conn = self.conn.lock();
        let raw: Option<Option<String>> = conn
            .query_row(
                "SELECT layout_json FROM workspace_state WHERE id = ?1",
                params![DEFAULT_WORKSPACE_ID],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| {
                AppError::storage(format!("Failed to load workspace layout: {e}")).with_source(e)
            })?;
        Ok(raw.flatten())
    }

    /// Records a recently opened file or database path.
    pub fn record_recent_file(&self, path: &str, kind: &str) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO recent_files (path, kind, last_opened_at)
             VALUES (?1, ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
             ON CONFLICT(path) DO UPDATE SET
                 kind           = excluded.kind,
                 last_opened_at = excluded.last_opened_at",
            params![path, kind],
        )
        .map_err(|e| {
            AppError::storage(format!("Failed to record recent file: {e}")).with_source(e)
        })?;
        Ok(())
    }

    /// Lists up to `limit` most recently opened files.
    pub fn list_recent_files(&self, limit: usize) -> Result<Vec<RecentFile>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT path, kind, last_opened_at
                 FROM recent_files
                 ORDER BY last_opened_at DESC
                 LIMIT ?1",
            )
            .map_err(|e| {
                AppError::storage(format!("Failed to prepare recent files query: {e}"))
                    .with_source(e)
            })?;
        let rows = stmt
            .query_map(params![limit as i64], |row| {
                Ok(RecentFile {
                    path: row.get(0)?,
                    kind: row.get(1)?,
                    last_opened_at: row.get(2)?,
                })
            })
            .map_err(|e| {
                AppError::storage(format!("Failed to query recent files: {e}")).with_source(e)
            })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| {
                AppError::storage(format!("Failed to read recent file row: {e}")).with_source(e)
            })?);
        }
        Ok(out)
    }

    /// Upserts a SQL console draft buffer for crash recovery.
    pub fn save_draft(
        &self,
        tab_id: &str,
        title: &str,
        content: &str,
        data_source_id: Option<&str>,
    ) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO draft_buffers (tab_id, title, content, data_source_id, updated_at)
             VALUES (?1, ?2, ?3, ?4, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
             ON CONFLICT(tab_id) DO UPDATE SET
                 title          = excluded.title,
                 content        = excluded.content,
                 data_source_id = excluded.data_source_id,
                 updated_at     = excluded.updated_at",
            params![tab_id, title, content, data_source_id],
        )
        .map_err(|e| {
            AppError::storage(format!("Failed to save draft '{tab_id}': {e}")).with_source(e)
        })?;
        Ok(())
    }

    /// Loads all persisted draft buffers ordered by most recent update.
    pub fn load_drafts(&self) -> Result<Vec<DraftRecord>> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT tab_id, title, content, data_source_id, updated_at
                 FROM draft_buffers
                 ORDER BY updated_at DESC",
            )
            .map_err(|e| {
                AppError::storage(format!("Failed to prepare drafts query: {e}")).with_source(e)
            })?;
        let rows = stmt
            .query_map([], |row| {
                Ok(DraftRecord {
                    tab_id: row.get(0)?,
                    title: row.get(1)?,
                    content: row.get(2)?,
                    data_source_id: row.get(3)?,
                    updated_at: row.get(4)?,
                })
            })
            .map_err(|e| {
                AppError::storage(format!("Failed to query drafts: {e}")).with_source(e)
            })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| {
                AppError::storage(format!("Failed to read draft row: {e}")).with_source(e)
            })?);
        }
        Ok(out)
    }

    /// Deletes a closed console tab's draft recovery buffer.
    pub fn delete_draft(&self, tab_id: &str) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "DELETE FROM draft_buffers WHERE tab_id = ?1",
            params![tab_id],
        )
        .map_err(|e| {
            AppError::storage(format!("Failed to delete draft '{tab_id}': {e}")).with_source(e)
        })?;
        Ok(())
    }

    /// Checkpoints and flushes the SQLite WAL cleanly on graceful shutdown.
    pub fn checkpoint_wal(&self) -> Result<()> {
        if self.path.is_none() {
            return Ok(());
        }
        let conn = self.conn.lock();
        conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);")
            .map_err(|e| {
                AppError::storage(format!("Failed to checkpoint WAL: {e}")).with_source(e)
            })?;
        Ok(())
    }
}

fn configure_connection(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )
    .map_err(|e| {
        AppError::storage(format!("Failed to configure SQLite WAL pragmas: {e}")).with_source(e)
    })
}

fn ensure_wal_sidecar_permissions(path: &Path) {
    let base = path.as_os_str().to_string_lossy();
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{base}{suffix}"));
        if let Err(err) = ensure_secure_file(&sidecar) {
            tracing::warn!(error = %err, "could not tighten WAL sidecar permissions");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrations::Migration;

    #[test]
    fn settings_window_recent_and_drafts_round_trip() {
        let store = StateStore::open_in_memory().unwrap();
        assert_eq!(store.schema_version().unwrap(), 4);

        store.set_setting("theme", &"dark".to_string()).unwrap();
        assert_eq!(
            store.get_setting::<String>("theme").unwrap(),
            Some("dark".to_string())
        );

        let win = WindowState {
            x: 50.0,
            y: 60.0,
            width: 1440.0,
            height: 900.0,
            maximized: true,
        };
        store.save_window_state(&win).unwrap();
        assert_eq!(store.load_window_state().unwrap(), Some(win));

        store.save_layout_json(r#"{"version":1}"#).unwrap();
        assert_eq!(
            store.load_layout_json().unwrap(),
            Some(r#"{"version":1}"#.to_string())
        );

        store
            .record_recent_file("/tmp/demo.sqlite", "sqlite")
            .unwrap();
        let recents = store.list_recent_files(10).unwrap();
        assert_eq!(recents.len(), 1);
        assert_eq!(recents[0].path, "/tmp/demo.sqlite");

        store
            .save_draft("tab-1", "console.sql", "SELECT 1;", None)
            .unwrap();
        let drafts = store.load_drafts().unwrap();
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].content, "SELECT 1;");
    }

    #[test]
    fn file_backed_store_uses_wal_and_0600_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("rudmes-secure").join("state.db");
        let store = StateStore::open(&db_path).unwrap();
        store.save_layout_json("{}").unwrap();
        store.checkpoint_wal().unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = std::fs::metadata(db_path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            let file_mode = std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o600);
        }
    }

    #[test]
    fn migration_creates_backup_on_existing_db() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("state.db");
        let mut conn = Connection::open(&db_path).unwrap();
        let v1 = &STATE_MIGRATIONS[..1];
        assert_eq!(run_migrations(&mut conn, Some(&db_path), v1).unwrap(), 1);

        let v2 = &STATE_MIGRATIONS[..2];
        assert_eq!(run_migrations(&mut conn, Some(&db_path), v2).unwrap(), 2);
        assert!(db_path.with_extension("db.v1.bak").exists());

        let extra = [
            STATE_MIGRATIONS[0],
            STATE_MIGRATIONS[1],
            Migration {
                version: 3,
                name: "noop",
                sql: "SELECT 1;",
            },
        ];
        assert_eq!(
            run_migrations(&mut conn, Some(&db_path), &extra).unwrap(),
            3
        );
        assert!(db_path.with_extension("db.v2.bak").exists());
    }
}
