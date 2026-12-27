//! Ordered, transactional SQLite schema migrations with automatic `*.bak` backup.

use crate::permissions::ensure_secure_file;
use rudmes_core::{AppError, ErrorCode, Result};
use rusqlite::Connection;
use std::fs;
use std::path::Path;

/// A single idempotent schema migration step.
#[derive(Debug, Clone, Copy)]
pub struct Migration {
    pub version: i64,
    pub name: &'static str,
    pub sql: &'static str,
}

/// Ordered migrations for `state.db`.
pub const STATE_MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "create_app_settings",
        sql: "
            CREATE TABLE IF NOT EXISTS app_settings (
                key        TEXT PRIMARY KEY,
                value_json TEXT NOT NULL,
                updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
            );
        ",
    },
    Migration {
        version: 2,
        name: "create_workspace_state",
        sql: "
            CREATE TABLE IF NOT EXISTS workspace_state (
                id          TEXT PRIMARY KEY,
                layout_json TEXT,
                window_json TEXT,
                updated_at  TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
            );
        ",
    },
    Migration {
        version: 3,
        name: "create_recent_files",
        sql: "
            CREATE TABLE IF NOT EXISTS recent_files (
                path           TEXT PRIMARY KEY,
                kind           TEXT NOT NULL,
                last_opened_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
            );
            CREATE INDEX IF NOT EXISTS idx_recent_files_opened
                ON recent_files (last_opened_at DESC);
        ",
    },
    Migration {
        version: 4,
        name: "create_draft_buffers",
        sql: "
            CREATE TABLE IF NOT EXISTS draft_buffers (
                tab_id         TEXT PRIMARY KEY,
                title          TEXT NOT NULL,
                content        TEXT NOT NULL,
                data_source_id TEXT,
                updated_at     TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
            );
        ",
    },
];

/// Runs any pending migrations inside a transaction.
///
/// If `db_path` already exists with prior schema data, creates a `*.bak`
/// copy before modifying the database.
pub fn run_migrations(
    conn: &mut Connection,
    db_path: Option<&Path>,
    migrations: &[Migration],
) -> Result<i64> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version    INTEGER PRIMARY KEY,
            name       TEXT NOT NULL,
            applied_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
        );",
    )
    .map_err(|e| {
        AppError::new(
            ErrorCode::Migration,
            format!("Failed to initialize schema_migrations table: {e}"),
        )
        .with_source(e)
    })?;

    let current: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )
        .map_err(|e| {
            AppError::new(
                ErrorCode::Migration,
                format!("Failed to query schema version: {e}"),
            )
            .with_source(e)
        })?;

    let pending: Vec<&Migration> = migrations.iter().filter(|m| m.version > current).collect();
    if pending.is_empty() {
        return Ok(current);
    }

    if current > 0
        && let Some(path) = db_path
        && path.exists()
    {
        let backup_path = path.with_extension(format!("db.v{current}.bak"));
        fs::copy(path, &backup_path).map_err(|e| {
            AppError::new(
                ErrorCode::Migration,
                format!(
                    "Failed to create pre-migration backup {}: {e}",
                    backup_path.display()
                ),
            )
            .with_source(e)
        })?;
        ensure_secure_file(&backup_path)?;
        tracing::info!(
            backup = %backup_path.display(),
            from_version = current,
            "created pre-migration database backup"
        );
    }

    let mut latest = current;
    for migration in pending {
        let tx = conn.transaction().map_err(|e| {
            AppError::new(
                ErrorCode::Migration,
                format!(
                    "Failed to begin transaction for migration v{} ({}): {e}",
                    migration.version, migration.name
                ),
            )
            .with_source(e)
        })?;

        tx.execute_batch(migration.sql).map_err(|e| {
            AppError::new(
                ErrorCode::Migration,
                format!(
                    "Migration v{} ({}) failed: {e}",
                    migration.version, migration.name
                ),
            )
            .with_source(e)
        })?;

        tx.execute(
            "INSERT INTO schema_migrations (version, name) VALUES (?1, ?2)",
            rusqlite::params![migration.version, migration.name],
        )
        .map_err(|e| {
            AppError::new(
                ErrorCode::Migration,
                format!(
                    "Failed to record migration v{} ({}): {e}",
                    migration.version, migration.name
                ),
            )
            .with_source(e)
        })?;

        tx.commit().map_err(|e| {
            AppError::new(
                ErrorCode::Migration,
                format!(
                    "Failed to commit migration v{} ({}): {e}",
                    migration.version, migration.name
                ),
            )
            .with_source(e)
        })?;

        latest = migration.version;
    }

    Ok(latest)
}
