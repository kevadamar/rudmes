//! Disk-backed catalog cache (`catalog.db` + FTS5) for instant Explorer and
//! `Cmd+O` Go-to-Object without holding thousands of objects in RAM.

use crate::migrations::{Migration, run_migrations};
use crate::permissions::{default_data_dir, ensure_secure_dir, ensure_secure_file};
use parking_lot::Mutex;
use rudmes_core::{AppError, DataSourceId, IntrospectionLevel, ObjectKind, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const CATALOG_MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "create_catalog_tables",
        sql: "
            CREATE TABLE IF NOT EXISTS schemas (
                data_source_id TEXT NOT NULL,
                catalog_name   TEXT NOT NULL DEFAULT '',
                schema_name    TEXT NOT NULL,
                hidden         INTEGER NOT NULL DEFAULT 0,
                level          TEXT NOT NULL DEFAULT 'level1',
                refreshed_at   TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
                PRIMARY KEY (data_source_id, catalog_name, schema_name)
            );

            CREATE TABLE IF NOT EXISTS db_objects (
                id             INTEGER PRIMARY KEY AUTOINCREMENT,
                data_source_id TEXT NOT NULL,
                catalog_name   TEXT NOT NULL DEFAULT '',
                schema_name    TEXT NOT NULL DEFAULT '',
                object_name    TEXT NOT NULL,
                object_kind    TEXT NOT NULL,
                row_estimate   INTEGER,
                comment        TEXT,
                ddl_source     TEXT,
                level          TEXT NOT NULL DEFAULT 'level1',
                UNIQUE (data_source_id, catalog_name, schema_name, object_name, object_kind)
            );
            CREATE INDEX IF NOT EXISTS idx_db_objects_ds_schema
                ON db_objects (data_source_id, schema_name, object_kind, object_name);

            CREATE TABLE IF NOT EXISTS object_columns (
                object_id      INTEGER NOT NULL REFERENCES db_objects(id) ON DELETE CASCADE,
                ordinal        INTEGER NOT NULL,
                column_name    TEXT NOT NULL,
                data_type      TEXT NOT NULL,
                nullable       INTEGER NOT NULL,
                primary_key    INTEGER NOT NULL,
                default_expr   TEXT,
                is_generated   INTEGER NOT NULL DEFAULT 0,
                comment        TEXT,
                PRIMARY KEY (object_id, ordinal)
            );

            CREATE TABLE IF NOT EXISTS object_indexes (
                object_id      INTEGER NOT NULL REFERENCES db_objects(id) ON DELETE CASCADE,
                index_name     TEXT NOT NULL,
                columns_json   TEXT NOT NULL,
                is_unique      INTEGER NOT NULL,
                is_primary     INTEGER NOT NULL,
                PRIMARY KEY (object_id, index_name)
            );

            CREATE TABLE IF NOT EXISTS object_foreign_keys (
                object_id       INTEGER NOT NULL REFERENCES db_objects(id) ON DELETE CASCADE,
                constraint_name TEXT NOT NULL,
                from_columns    TEXT NOT NULL,
                to_schema       TEXT NOT NULL,
                to_table        TEXT NOT NULL,
                to_columns      TEXT NOT NULL,
                on_update       TEXT,
                on_delete       TEXT,
                is_virtual      INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (object_id, constraint_name)
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS catalog_fts USING fts5(
                data_source_id UNINDEXED,
                object_id UNINDEXED,
                schema_name,
                object_name,
                object_kind UNINDEXED,
                detail_text,
                tokenize = 'unicode61 remove_diacritics 2'
            );
        ",
    },
    Migration {
        version: 2,
        name: "create_virtual_relations",
        sql: "
            CREATE TABLE IF NOT EXISTS virtual_relations (
                data_source_id TEXT NOT NULL,
                from_schema    TEXT NOT NULL,
                from_table     TEXT NOT NULL,
                from_column    TEXT NOT NULL,
                to_schema      TEXT NOT NULL,
                to_table       TEXT NOT NULL,
                to_column      TEXT NOT NULL,
                PRIMARY KEY (data_source_id, from_schema, from_table, from_column)
            );
        ",
    },
    Migration {
        version: 3,
        name: "align_catalog_fts_rowid_with_object_id",
        sql: "
            DELETE FROM catalog_fts;
            INSERT INTO catalog_fts (rowid, data_source_id, object_id, schema_name, object_name, object_kind, detail_text)
            SELECT o.id, o.data_source_id, o.id, o.schema_name, o.object_name, o.object_kind,
                   COALESCE((SELECT GROUP_CONCAT(c.column_name, ' ') FROM object_columns c WHERE c.object_id = o.id), '')
            FROM db_objects o;
        ",
    },
];

/// Cached schema entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedSchema {
    pub catalog_name: String,
    pub schema_name: String,
    pub hidden: bool,
    pub level: IntrospectionLevel,
}

/// Cached table/view/routine summary entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedObject {
    pub id: i64,
    pub data_source_id: DataSourceId,
    pub catalog_name: String,
    pub schema_name: String,
    pub name: String,
    pub kind: ObjectKind,
    pub row_estimate: Option<i64>,
    pub comment: Option<String>,
    pub ddl_source: Option<String>,
    pub level: IntrospectionLevel,
}

/// Cached column metadata for a table/view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedColumn {
    pub ordinal: u32,
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub primary_key: bool,
    pub default_expr: Option<String>,
    pub is_generated: bool,
    pub comment: Option<String>,
}

/// Cached index metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedIndex {
    pub name: String,
    pub columns: Vec<String>,
    pub is_unique: bool,
    pub is_primary: bool,
}

/// Cached physical or virtual foreign key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedForeignKey {
    pub constraint_name: String,
    pub from_columns: Vec<String>,
    pub to_schema: String,
    pub to_table: String,
    pub to_columns: Vec<String>,
    pub on_update: Option<String>,
    pub on_delete: Option<String>,
    pub is_virtual: bool,
}

/// Borrowed record passed to [`CatalogStore::upsert_table_detail`].
#[derive(Debug, Clone, Copy)]
pub struct ObjectDetailRecord<'a> {
    pub ds_id: DataSourceId,
    pub catalog_name: &'a str,
    pub schema_name: &'a str,
    pub name: &'a str,
    pub kind: ObjectKind,
    pub row_estimate: Option<i64>,
    pub comment: Option<&'a str>,
    pub ddl_source: Option<&'a str>,
    pub level: IntrospectionLevel,
    pub columns: &'a [CachedColumn],
    pub indexes: &'a [CachedIndex],
    pub foreign_keys: &'a [CachedForeignKey],
}

/// Complete detail bundle returned for Quick Documentation and DDL generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedTableDetail {
    pub object: CachedObject,
    pub columns: Vec<CachedColumn>,
    pub indexes: Vec<CachedIndex>,
    pub foreign_keys: Vec<CachedForeignKey>,
}

/// Detected or user-defined virtual foreign key relationship.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualRelation {
    pub from_schema: String,
    pub from_table: String,
    pub from_column: String,
    pub to_schema: String,
    pub to_table: String,
    pub to_column: String,
}

/// Fast FTS5 hit returned for `Cmd+O` Go-to-Database-Object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogSearchHit {
    pub data_source_id: DataSourceId,
    pub object_id: i64,
    pub schema_name: String,
    pub object_name: String,
    pub kind: ObjectKind,
    pub detail: String,
}

/// Thread-safe handle to `~/.local/share/rudmes/catalog.db`.
///
/// Uses a dedicated WAL read-only connection (`read_conn`) separate from the writer
/// (`conn`) on disk-backed databases so UI reads (Explorer, autocomplete, Go-to-Object)
/// never block waiting on background introspection writes.
#[derive(Clone)]
pub struct CatalogStore {
    conn: Arc<Mutex<Connection>>,
    read_conn: Arc<Mutex<Connection>>,
    path: Option<PathBuf>,
}

impl std::fmt::Debug for CatalogStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CatalogStore")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl CatalogStore {
    /// Opens (or creates) `~/.local/share/rudmes/catalog.db`.
    pub fn open_default() -> Result<Self> {
        let dir = default_data_dir()?;
        ensure_secure_dir(&dir)?;
        Self::open(&dir.join("catalog.db"))
    }

    /// Opens (or creates) `catalog.db` at `path` with WAL mode and `0600` permissions.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            ensure_secure_dir(parent)?;
        }
        let mut conn = Connection::open(path).map_err(|e| {
            AppError::storage(format!("Failed to open catalog database: {e}")).with_source(e)
        })?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA temp_store = MEMORY;
             PRAGMA cache_size = -16000;
             PRAGMA busy_timeout = 5000;",
        )
        .map_err(|e| {
            AppError::storage(format!("Failed to configure catalog pragmas: {e}")).with_source(e)
        })?;
        run_migrations(&mut conn, Some(path), CATALOG_MIGRATIONS)?;
        // Covering index for fast DataGrip-style schema visibility filtering & counting
        // without copying large catalog files into pre-migration backups.
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_schemas_ds_hidden
                 ON schemas (data_source_id, hidden, schema_name);",
        )
        .map_err(|e| AppError::storage(format!("Failed to create schema index: {e}")))?;
        ensure_secure_file(path)?;

        // Dedicated read-only WAL connection so UI reads never stall behind heavy
        // background introspection writes.
        let read_conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| {
            AppError::storage(format!("Failed to open read-only catalog handle: {e}"))
                .with_source(e)
        })?;
        read_conn
            .execute_batch(
                "PRAGMA query_only = ON;
                 PRAGMA temp_store = MEMORY;
                 PRAGMA cache_size = -16000;
                 PRAGMA mmap_size = 67108864;
                 PRAGMA busy_timeout = 5000;",
            )
            .map_err(|e| {
                AppError::storage(format!("Failed to configure catalog read pragmas: {e}"))
                    .with_source(e)
            })?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            read_conn: Arc::new(Mutex::new(read_conn)),
            path: Some(path.to_path_buf()),
        })
    }

    /// Opens an in-memory catalog store for fast headless tests.
    pub fn open_in_memory() -> Result<Self> {
        let mut conn = Connection::open_in_memory().map_err(|e| {
            AppError::storage(format!("Failed to open in-memory catalog: {e}")).with_source(e)
        })?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")
            .map_err(|e| AppError::storage(format!("PRAGMA failed: {e}")).with_source(e))?;
        run_migrations(&mut conn, None, CATALOG_MIGRATIONS)?;
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_schemas_ds_hidden
                 ON schemas (data_source_id, hidden, schema_name);",
        )
        .map_err(|e| AppError::storage(format!("Failed to create schema index: {e}")))?;
        let shared = Arc::new(Mutex::new(conn));
        Ok(Self {
            conn: shared.clone(),
            read_conn: shared,
            path: None,
        })
    }

    /// Replaces the schema list for a data source while preserving hidden flags.
    pub fn upsert_schemas(&self, ds_id: DataSourceId, schemas: &[CachedSchema]) -> Result<()> {
        let ds = ds_id.to_string();
        let mut conn = self.conn.lock();
        let tx = conn.transaction().map_err(storage_err("begin tx"))?;
        for s in schemas {
            tx.execute(
                "INSERT INTO schemas (data_source_id, catalog_name, schema_name, hidden, level)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(data_source_id, catalog_name, schema_name) DO UPDATE SET
                     level        = excluded.level,
                     refreshed_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
                params![
                    ds,
                    s.catalog_name,
                    s.schema_name,
                    i64::from(s.hidden),
                    level_str(s.level)
                ],
            )
            .map_err(storage_err("upsert schema"))?;
        }
        tx.commit().map_err(storage_err("commit schemas"))?;
        Ok(())
    }

    /// Lists cached schemas for a data source.
    ///
    /// Falls back to distinct schemas present in `db_objects` if `schemas` is still
    /// empty (for instance, recovering gracefully from an interrupted earlier run).
    pub fn list_schemas(&self, ds_id: DataSourceId) -> Result<Vec<CachedSchema>> {
        let ds = ds_id.to_string();
        let conn = self.read_conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT catalog_name, schema_name, hidden, level
                 FROM schemas
                 WHERE data_source_id = ?1
                 ORDER BY catalog_name, schema_name",
            )
            .map_err(storage_err("prepare list_schemas"))?;
        let rows = stmt
            .query_map(params![ds], |row| {
                Ok(CachedSchema {
                    catalog_name: row.get(0)?,
                    schema_name: row.get(1)?,
                    hidden: row.get::<_, i64>(2)? != 0,
                    level: parse_level(&row.get::<_, String>(3)?),
                })
            })
            .map_err(storage_err("query list_schemas"))?;
        let schemas = rows
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(storage_err("read schema row"))?;
        if !schemas.is_empty() {
            return Ok(schemas);
        }

        let mut fallback = conn
            .prepare(
                "SELECT DISTINCT catalog_name, schema_name
                 FROM db_objects
                 WHERE data_source_id = ?1 AND schema_name <> ''
                 ORDER BY catalog_name, schema_name",
            )
            .map_err(storage_err("prepare fallback list_schemas"))?;
        let fb_rows = fallback
            .query_map(params![ds], |row| {
                Ok(CachedSchema {
                    catalog_name: row.get(0)?,
                    schema_name: row.get(1)?,
                    hidden: false,
                    level: IntrospectionLevel::Level1,
                })
            })
            .map_err(storage_err("query fallback list_schemas"))?;
        fb_rows
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(storage_err("read fallback schema row"))
    }

    /// Toggles schema visibility in the Database Explorer.
    pub fn set_schema_hidden(
        &self,
        ds_id: DataSourceId,
        schema_name: &str,
        hidden: bool,
    ) -> Result<()> {
        let ds = ds_id.to_string();
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE schemas SET hidden = ?1 WHERE data_source_id = ?2 AND schema_name = ?3",
            params![i64::from(hidden), ds, schema_name],
        )
        .map_err(storage_err("set_schema_hidden"))?;
        Ok(())
    }

    /// Applies an explicit DataGrip-style schema selection in one atomic transaction:
    /// schemas in `visible_schemas` are marked visible (`hidden = 0`) and all other cached
    /// schemas for `ds_id` are marked hidden (`hidden = 1`).
    pub fn set_schemas_visibility(
        &self,
        ds_id: DataSourceId,
        visible_schemas: &HashSet<String>,
    ) -> Result<()> {
        let ds = ds_id.to_string();
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction()
            .map_err(storage_err("begin set_schemas_visibility"))?;
        tx.execute(
            "UPDATE schemas SET hidden = 1 WHERE data_source_id = ?1",
            params![ds],
        )
        .map_err(storage_err("hide all schemas"))?;
        if !visible_schemas.is_empty() {
            let mut stmt = tx
                .prepare_cached(
                    "UPDATE schemas SET hidden = 0
                     WHERE data_source_id = ?1 AND schema_name = ?2",
                )
                .map_err(storage_err("prepare show schema"))?;
            for name in visible_schemas {
                stmt.execute(params![ds, name])
                    .map_err(storage_err("show schema"))?;
            }
        }
        tx.commit()
            .map_err(storage_err("commit set_schemas_visibility"))?;
        Ok(())
    }

    /// Lists only visible (`hidden = 0`) schemas using the covering `idx_schemas_ds_hidden`
    /// index — O(visible schemas) instead of scanning thousands of hidden tenant schemas.
    pub fn list_visible_schemas(
        &self,
        ds_id: DataSourceId,
        limit: Option<usize>,
    ) -> Result<Vec<CachedSchema>> {
        let ds = ds_id.to_string();
        let conn = self.read_conn.lock();
        let lim = limit.map_or(-1i64, |n| n as i64);
        let mut stmt = conn
            .prepare(
                "SELECT catalog_name, schema_name, hidden, level
                 FROM schemas
                 WHERE data_source_id = ?1 AND hidden = 0
                 ORDER BY catalog_name, schema_name
                 LIMIT ?2",
            )
            .map_err(storage_err("prepare list_visible_schemas"))?;
        let rows = stmt
            .query_map(params![ds, lim], |row| {
                Ok(CachedSchema {
                    catalog_name: row.get(0)?,
                    schema_name: row.get(1)?,
                    hidden: row.get::<_, i64>(2)? != 0,
                    level: parse_level(&row.get::<_, String>(3)?),
                })
            })
            .map_err(storage_err("query list_visible_schemas"))?;
        let visible = rows
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(storage_err("read visible schema row"))?;
        if !visible.is_empty() {
            return Ok(visible);
        }

        // Only fall back to `db_objects` if `schemas` has zero rows at all for `ds_id`.
        let has_any_schema: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM schemas WHERE data_source_id = ?1)",
                params![ds],
                |row| row.get::<_, i64>(0),
            )
            .map_err(storage_err("check any schema"))?
            != 0;
        if has_any_schema {
            return Ok(Vec::new());
        }

        let mut fallback = conn
            .prepare(
                "SELECT DISTINCT catalog_name, schema_name
                 FROM db_objects
                 WHERE data_source_id = ?1 AND schema_name <> ''
                 ORDER BY catalog_name, schema_name
                 LIMIT ?2",
            )
            .map_err(storage_err("prepare fallback visible schemas"))?;
        let fb_rows = fallback
            .query_map(params![ds, lim], |row| {
                Ok(CachedSchema {
                    catalog_name: row.get(0)?,
                    schema_name: row.get(1)?,
                    hidden: false,
                    level: IntrospectionLevel::Level1,
                })
            })
            .map_err(storage_err("query fallback visible schemas"))?;
        fb_rows
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(storage_err("read fallback visible schema row"))
    }

    /// Returns `(visible_count, total_count)` of known schemas for `ds_id` via an
    /// indexed SQL aggregate without allocating `CachedSchema` rows in RAM.
    pub fn count_schemas(&self, ds_id: DataSourceId) -> Result<(usize, usize)> {
        let ds = ds_id.to_string();
        let conn = self.read_conn.lock();
        let (vis, total): (i64, i64) = conn
            .query_row(
                "SELECT COALESCE(SUM(CASE WHEN hidden = 0 THEN 1 ELSE 0 END), 0), COUNT(*)
                 FROM schemas
                 WHERE data_source_id = ?1",
                params![ds],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(storage_err("count_schemas"))?;
        if total > 0 {
            return Ok((vis.max(0) as usize, total.max(0) as usize));
        }

        let fb_count: i64 = conn
            .query_row(
                "SELECT COUNT(DISTINCT schema_name)
                 FROM db_objects
                 WHERE data_source_id = ?1 AND schema_name <> ''",
                params![ds],
                |row| row.get(0),
            )
            .map_err(storage_err("fallback count_schemas"))?;
        let n = fb_count.max(0) as usize;
        Ok((n, n))
    }

    /// Deletes cached `db_objects` and `catalog_fts` rows belonging to hidden/unselected
    /// schemas for `ds_id`, keeping `catalog.db` lean and FTS5 searches fast when users
    /// deselect thousands of tenant schemas.
    pub fn prune_hidden_objects(&self, ds_id: DataSourceId) -> Result<usize> {
        let ds = ds_id.to_string();
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction()
            .map_err(storage_err("begin prune_hidden_objects"))?;
        tx.execute(
            "DELETE FROM catalog_fts
             WHERE rowid IN (
                 SELECT o.id FROM db_objects o
                 JOIN schemas s
                   ON s.data_source_id = o.data_source_id
                  AND s.schema_name = o.schema_name
                 WHERE o.data_source_id = ?1 AND s.hidden = 1
             )",
            params![ds],
        )
        .map_err(storage_err("prune hidden fts"))?;
        let deleted = tx
            .execute(
                "DELETE FROM db_objects
                 WHERE data_source_id = ?1
                   AND schema_name IN (
                       SELECT schema_name FROM schemas
                       WHERE data_source_id = ?1 AND hidden = 1
                   )",
                params![ds],
            )
            .map_err(storage_err("prune hidden objects"))?;
        tx.execute(
            "DELETE FROM virtual_relations
             WHERE data_source_id = ?1
               AND from_schema IN (
                   SELECT schema_name FROM schemas
                   WHERE data_source_id = ?1 AND hidden = 1
               )",
            params![ds],
        )
        .map_err(storage_err("prune hidden vrels"))?;
        tx.commit()
            .map_err(storage_err("commit prune_hidden_objects"))?;
        if deleted > 0 {
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE); PRAGMA optimize;");
        }
        Ok(deleted)
    }

    /// Replaces one object's detail (columns, indexes, FKs, DDL) — fragment refresh.
    pub fn upsert_table_detail(&self, record: &ObjectDetailRecord<'_>) -> Result<i64> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction()
            .map_err(storage_err("begin upsert detail"))?;
        let object_id = Self::upsert_table_detail_in_tx(&tx, record)?;
        tx.commit().map_err(storage_err("commit detail"))?;
        Ok(object_id)
    }

    /// Replaces a batch of object details inside a single SQLite WAL transaction,
    /// eliminating per-table `fsync` overhead during bulk schema introspection.
    pub fn upsert_table_details_batch(&self, records: &[ObjectDetailRecord<'_>]) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction()
            .map_err(storage_err("begin batch upsert detail"))?;
        for record in records {
            let _ = Self::upsert_table_detail_in_tx(&tx, record)?;
        }
        tx.commit().map_err(storage_err("commit batch detail"))?;
        Ok(())
    }

    fn upsert_table_detail_in_tx(
        tx: &rusqlite::Transaction<'_>,
        record: &ObjectDetailRecord<'_>,
    ) -> Result<i64> {
        let ObjectDetailRecord {
            ds_id,
            catalog_name,
            schema_name,
            name,
            kind,
            row_estimate,
            comment,
            ddl_source,
            level,
            columns,
            indexes,
            foreign_keys,
        } = *record;
        let ds = ds_id.to_string();
        let kind_s = kind_to_str(kind);
        let level_s = level_str(level);

        {
            let mut stmt = tx
                .prepare_cached(
                    "INSERT INTO db_objects (
                         data_source_id, catalog_name, schema_name, object_name, object_kind,
                         row_estimate, comment, ddl_source, level
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                     ON CONFLICT(data_source_id, catalog_name, schema_name, object_name, object_kind)
                     DO UPDATE SET
                         row_estimate = COALESCE(excluded.row_estimate, db_objects.row_estimate),
                         comment      = COALESCE(excluded.comment, db_objects.comment),
                         ddl_source   = COALESCE(excluded.ddl_source, db_objects.ddl_source),
                         level        = CASE
                             WHEN excluded.level = 'level1' AND db_objects.level <> 'level1'
                             THEN db_objects.level
                             ELSE excluded.level
                         END",
                )
                .map_err(storage_err("prepare upsert db_object"))?;
            stmt.execute(params![
                ds,
                catalog_name,
                schema_name,
                name,
                kind_s,
                row_estimate,
                comment,
                ddl_source,
                level_s
            ])
            .map_err(storage_err("upsert db_object"))?;
        }

        let object_id: i64 = {
            let mut stmt = tx
                .prepare_cached(
                    "SELECT id FROM db_objects
                     WHERE data_source_id = ?1 AND catalog_name = ?2
                       AND schema_name = ?3 AND object_name = ?4 AND object_kind = ?5",
                )
                .map_err(storage_err("prepare fetch db_object id"))?;
            stmt.query_row(
                params![ds, catalog_name, schema_name, name, kind_s],
                |row| row.get(0),
            )
            .map_err(storage_err("fetch db_object id"))?
        };

        if !matches!(level, IntrospectionLevel::Level1) {
            tx.prepare_cached("DELETE FROM object_columns WHERE object_id = ?1")
                .map_err(storage_err("prepare clear columns"))?
                .execute(params![object_id])
                .map_err(storage_err("clear columns"))?;
            if !columns.is_empty() {
                let mut col_stmt = tx
                    .prepare_cached(
                        "INSERT INTO object_columns (
                             object_id, ordinal, column_name, data_type, nullable,
                             primary_key, default_expr, is_generated, comment
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    )
                    .map_err(storage_err("prepare insert column"))?;
                for c in columns {
                    col_stmt
                        .execute(params![
                            object_id,
                            i64::from(c.ordinal),
                            c.name,
                            c.data_type,
                            i64::from(c.nullable),
                            i64::from(c.primary_key),
                            c.default_expr,
                            i64::from(c.is_generated),
                            c.comment,
                        ])
                        .map_err(storage_err("insert column"))?;
                }
            }

            tx.prepare_cached("DELETE FROM object_indexes WHERE object_id = ?1")
                .map_err(storage_err("prepare clear indexes"))?
                .execute(params![object_id])
                .map_err(storage_err("clear indexes"))?;
            if !indexes.is_empty() {
                let mut idx_stmt = tx
                    .prepare_cached(
                        "INSERT INTO object_indexes (object_id, index_name, columns_json, is_unique, is_primary)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                    )
                    .map_err(storage_err("prepare insert index"))?;
                for idx in indexes {
                    let cols_json = serde_json::to_string(&idx.columns)
                        .map_err(|e| AppError::storage(format!("serialize index cols: {e}")))?;
                    idx_stmt
                        .execute(params![
                            object_id,
                            idx.name,
                            cols_json,
                            i64::from(idx.is_unique),
                            i64::from(idx.is_primary),
                        ])
                        .map_err(storage_err("insert index"))?;
                }
            }

            tx.prepare_cached("DELETE FROM object_foreign_keys WHERE object_id = ?1")
                .map_err(storage_err("prepare clear fks"))?
                .execute(params![object_id])
                .map_err(storage_err("clear fks"))?;
            if !foreign_keys.is_empty() {
                let mut fk_stmt = tx
                    .prepare_cached(
                        "INSERT INTO object_foreign_keys (
                             object_id, constraint_name, from_columns, to_schema, to_table,
                             to_columns, on_update, on_delete, is_virtual
                         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    )
                    .map_err(storage_err("prepare insert fk"))?;
                for fk in foreign_keys {
                    let from_json = serde_json::to_string(&fk.from_columns)
                        .map_err(|e| AppError::storage(format!("serialize fk from cols: {e}")))?;
                    let to_json = serde_json::to_string(&fk.to_columns)
                        .map_err(|e| AppError::storage(format!("serialize fk to cols: {e}")))?;
                    fk_stmt
                        .execute(params![
                            object_id,
                            fk.constraint_name,
                            from_json,
                            fk.to_schema,
                            fk.to_table,
                            to_json,
                            fk.on_update,
                            fk.on_delete,
                            i64::from(fk.is_virtual),
                        ])
                        .map_err(storage_err("insert fk"))?;
                }
            }
        }

        // Update FTS5 index keyed by `rowid = object_id` for O(log N) deletes/inserts
        // instead of scanning UNINDEXED `object_id` across tens of thousands of rows.
        let skip_fts_update = if matches!(level, IntrospectionLevel::Level1) {
            tx.prepare_cached("SELECT 1 FROM catalog_fts WHERE rowid = ?1")
                .map_err(storage_err("prepare check fts"))?
                .query_row(params![object_id], |_| Ok(()))
                .optional()
                .map_err(storage_err("check fts"))?
                .is_some()
        } else {
            false
        };
        if !skip_fts_update {
            let detail_text = columns
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            tx.prepare_cached("DELETE FROM catalog_fts WHERE rowid = ?1")
                .map_err(storage_err("prepare delete fts"))?
                .execute(params![object_id])
                .map_err(storage_err("delete fts"))?;
            tx.prepare_cached(
                "INSERT INTO catalog_fts (rowid, data_source_id, object_id, schema_name, object_name, object_kind, detail_text)
                 VALUES (?1, ?2, ?1, ?3, ?4, ?5, ?6)",
            )
            .map_err(storage_err("prepare insert fts"))?
            .execute(params![object_id, ds, schema_name, name, kind_s, detail_text])
            .map_err(storage_err("insert fts"))?;
        }

        Ok(object_id)
    }

    /// Lists cached objects for a data source with optional schema and substring filters.
    pub fn list_objects(
        &self,
        ds_id: DataSourceId,
        schema_filter: Option<&str>,
        name_contains: Option<&str>,
        limit: usize,
    ) -> Result<Vec<CachedObject>> {
        let ds = ds_id.to_string();
        let conn = self.read_conn.lock();
        let like_pattern = name_contains
            .filter(|q| !q.is_empty())
            .map(|q| format!("%{}%", q.to_ascii_lowercase()));

        let mut stmt = conn
            .prepare(
                "SELECT id, catalog_name, schema_name, object_name, object_kind,
                        row_estimate, comment, ddl_source, level
                 FROM db_objects
                 WHERE data_source_id = ?1
                   AND (?2 IS NULL OR schema_name = ?2)
                   AND (?3 IS NULL OR LOWER(object_name) LIKE ?3)
                 ORDER BY schema_name, object_kind, object_name
                 LIMIT ?4",
            )
            .map_err(storage_err("prepare list_objects"))?;

        let rows = stmt
            .query_map(
                params![ds, schema_filter, like_pattern, limit as i64],
                |row| {
                    Ok(CachedObject {
                        id: row.get(0)?,
                        data_source_id: ds_id,
                        catalog_name: row.get(1)?,
                        schema_name: row.get(2)?,
                        name: row.get(3)?,
                        kind: str_to_kind(&row.get::<_, String>(4)?),
                        row_estimate: row.get(5)?,
                        comment: row.get(6)?,
                        ddl_source: row.get(7)?,
                        level: parse_level(&row.get::<_, String>(8)?),
                    })
                },
            )
            .map_err(storage_err("query list_objects"))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(storage_err("read object row"))
    }

    /// Counts cached objects across one data source (lightweight Explorer badge).
    pub fn count_objects(&self, ds_id: DataSourceId) -> Result<u64> {
        let ds = ds_id.to_string();
        let conn = self.read_conn.lock();
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM db_objects WHERE data_source_id = ?1",
                params![ds],
                |row| row.get(0),
            )
            .map_err(storage_err("count_objects"))?;
        Ok(count.max(0) as u64)
    }

    /// Fetches full details (columns, indexes, FKs, DDL) for one cached object.
    pub fn get_table_detail(&self, object_id: i64) -> Result<Option<CachedTableDetail>> {
        let conn = self.read_conn.lock();
        let obj: Option<CachedObject> = conn
            .query_row(
                "SELECT id, data_source_id, catalog_name, schema_name, object_name,
                        object_kind, row_estimate, comment, ddl_source, level
                 FROM db_objects WHERE id = ?1",
                params![object_id],
                |row| {
                    let ds_str: String = row.get(1)?;
                    let ds_id = DataSourceId::parse(&ds_str).unwrap_or_default();
                    Ok(CachedObject {
                        id: row.get(0)?,
                        data_source_id: ds_id,
                        catalog_name: row.get(2)?,
                        schema_name: row.get(3)?,
                        name: row.get(4)?,
                        kind: str_to_kind(&row.get::<_, String>(5)?),
                        row_estimate: row.get(6)?,
                        comment: row.get(7)?,
                        ddl_source: row.get(8)?,
                        level: parse_level(&row.get::<_, String>(9)?),
                    })
                },
            )
            .optional()
            .map_err(storage_err("get object"))?;

        let Some(object) = obj else {
            return Ok(None);
        };

        let mut col_stmt = conn
            .prepare(
                "SELECT ordinal, column_name, data_type, nullable, primary_key,
                        default_expr, is_generated, comment
                 FROM object_columns WHERE object_id = ?1 ORDER BY ordinal",
            )
            .map_err(storage_err("prepare cols"))?;
        let columns = col_stmt
            .query_map(params![object_id], |row| {
                Ok(CachedColumn {
                    ordinal: row.get::<_, i64>(0)? as u32,
                    name: row.get(1)?,
                    data_type: row.get(2)?,
                    nullable: row.get::<_, i64>(3)? != 0,
                    primary_key: row.get::<_, i64>(4)? != 0,
                    default_expr: row.get(5)?,
                    is_generated: row.get::<_, i64>(6)? != 0,
                    comment: row.get(7)?,
                })
            })
            .map_err(storage_err("query cols"))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(storage_err("read col"))?;

        let mut idx_stmt = conn
            .prepare(
                "SELECT index_name, columns_json, is_unique, is_primary
                 FROM object_indexes WHERE object_id = ?1 ORDER BY index_name",
            )
            .map_err(storage_err("prepare idx"))?;
        let indexes = idx_stmt
            .query_map(params![object_id], |row| {
                let cols_raw: String = row.get(1)?;
                let columns: Vec<String> = serde_json::from_str(&cols_raw).unwrap_or_default();
                Ok(CachedIndex {
                    name: row.get(0)?,
                    columns,
                    is_unique: row.get::<_, i64>(2)? != 0,
                    is_primary: row.get::<_, i64>(3)? != 0,
                })
            })
            .map_err(storage_err("query idx"))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(storage_err("read idx"))?;

        let mut fk_stmt = conn
            .prepare(
                "SELECT constraint_name, from_columns, to_schema, to_table,
                        to_columns, on_update, on_delete, is_virtual
                 FROM object_foreign_keys WHERE object_id = ?1 ORDER BY constraint_name",
            )
            .map_err(storage_err("prepare fks"))?;
        let foreign_keys = fk_stmt
            .query_map(params![object_id], |row| {
                let from_raw: String = row.get(1)?;
                let to_raw: String = row.get(4)?;
                Ok(CachedForeignKey {
                    constraint_name: row.get(0)?,
                    from_columns: serde_json::from_str(&from_raw).unwrap_or_default(),
                    to_schema: row.get(2)?,
                    to_table: row.get(3)?,
                    to_columns: serde_json::from_str(&to_raw).unwrap_or_default(),
                    on_update: row.get(5)?,
                    on_delete: row.get(6)?,
                    is_virtual: row.get::<_, i64>(7)? != 0,
                })
            })
            .map_err(storage_err("query fks"))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(storage_err("read fk"))?;

        Ok(Some(CachedTableDetail {
            object,
            columns,
            indexes,
            foreign_keys,
        }))
    }

    /// Searches objects across data sources using SQLite FTS5 prefix matching (< 10 ms).
    pub fn search_objects(
        &self,
        query: &str,
        ds_filter: Option<DataSourceId>,
        limit: usize,
    ) -> Result<Vec<CatalogSearchHit>> {
        let trimmed = query.trim();
        let conn = self.read_conn.lock();
        if trimmed.is_empty() {
            let ds_s = ds_filter.map(|id| id.to_string());
            let mut stmt = conn
                .prepare(
                    "SELECT data_source_id, id, schema_name, object_name, object_kind
                     FROM db_objects
                     WHERE (?1 IS NULL OR data_source_id = ?1)
                     ORDER BY object_name
                     LIMIT ?2",
                )
                .map_err(storage_err("prepare empty search"))?;
            let rows = stmt
                .query_map(params![ds_s, limit as i64], |row| {
                    let ds_str: String = row.get(0)?;
                    Ok(CatalogSearchHit {
                        data_source_id: DataSourceId::parse(&ds_str).unwrap_or_default(),
                        object_id: row.get(1)?,
                        schema_name: row.get(2)?,
                        object_name: row.get(3)?,
                        kind: str_to_kind(&row.get::<_, String>(4)?),
                        detail: String::new(),
                    })
                })
                .map_err(storage_err("query empty search"))?;
            return rows
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(storage_err("read empty search"));
        }

        let fts_query = build_fts_query(trimmed);
        let ds_s = ds_filter.map(|id| id.to_string());
        let mut stmt = conn
            .prepare(
                "SELECT data_source_id, object_id, schema_name, object_name, object_kind, detail_text
                 FROM catalog_fts
                 WHERE catalog_fts MATCH ?1
                   AND (?2 IS NULL OR data_source_id = ?2)
                 ORDER BY rank
                 LIMIT ?3",
            )
            .map_err(storage_err("prepare fts search"))?;
        let rows = stmt
            .query_map(params![fts_query, ds_s, limit as i64], |row| {
                let ds_str: String = row.get(0)?;
                Ok(CatalogSearchHit {
                    data_source_id: DataSourceId::parse(&ds_str).unwrap_or_default(),
                    object_id: row.get(1)?,
                    schema_name: row.get(2)?,
                    object_name: row.get(3)?,
                    kind: str_to_kind(&row.get::<_, String>(4)?),
                    detail: row.get(5)?,
                })
            })
            .map_err(storage_err("query fts search"))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(storage_err("read fts hit"))
    }

    /// Removes one cached schema and all its objects (`ForgetSchema`).
    pub fn forget_schema(&self, ds_id: DataSourceId, schema_name: &str) -> Result<()> {
        let ds = ds_id.to_string();
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction()
            .map_err(storage_err("begin forget_schema"))?;
        tx.execute(
            "DELETE FROM catalog_fts
             WHERE rowid IN (
                 SELECT id FROM db_objects WHERE data_source_id = ?1 AND schema_name = ?2
             )",
            params![ds, schema_name],
        )
        .map_err(storage_err("delete fts schema"))?;
        tx.execute(
            "DELETE FROM db_objects
             WHERE data_source_id = ?1 AND schema_name = ?2",
            params![ds, schema_name],
        )
        .map_err(storage_err("delete objects schema"))?;
        tx.execute(
            "DELETE FROM schemas
             WHERE data_source_id = ?1 AND schema_name = ?2",
            params![ds, schema_name],
        )
        .map_err(storage_err("delete schema"))?;
        tx.execute(
            "DELETE FROM virtual_relations
             WHERE data_source_id = ?1 AND from_schema = ?2",
            params![ds, schema_name],
        )
        .map_err(storage_err("delete virtual rels schema"))?;
        tx.commit().map_err(storage_err("commit forget_schema"))?;
        Ok(())
    }

    /// Removes all cached metadata for a data source (`ForgetModel`).
    pub fn forget_datasource(&self, ds_id: DataSourceId) -> Result<()> {
        let ds = ds_id.to_string();
        let mut conn = self.conn.lock();
        let tx = conn.transaction().map_err(storage_err("begin forget_ds"))?;
        tx.execute(
            "DELETE FROM catalog_fts
             WHERE rowid IN (
                 SELECT id FROM db_objects WHERE data_source_id = ?1
             )",
            params![ds],
        )
        .map_err(storage_err("delete fts ds"))?;
        tx.execute(
            "DELETE FROM db_objects WHERE data_source_id = ?1",
            params![ds],
        )
        .map_err(storage_err("delete objects ds"))?;
        tx.execute("DELETE FROM schemas WHERE data_source_id = ?1", params![ds])
            .map_err(storage_err("delete schemas ds"))?;
        tx.execute(
            "DELETE FROM virtual_relations WHERE data_source_id = ?1",
            params![ds],
        )
        .map_err(storage_err("delete vrels ds"))?;
        tx.commit().map_err(storage_err("commit forget_ds"))?;
        Ok(())
    }

    /// Replaces detected virtual foreign key relationships for a data source.
    pub fn replace_virtual_relations(
        &self,
        ds_id: DataSourceId,
        rels: &[VirtualRelation],
    ) -> Result<()> {
        let ds = ds_id.to_string();
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction()
            .map_err(storage_err("begin replace vrels"))?;
        tx.execute(
            "DELETE FROM virtual_relations WHERE data_source_id = ?1",
            params![ds],
        )
        .map_err(storage_err("clear vrels"))?;
        for r in rels {
            tx.execute(
                "INSERT INTO virtual_relations (
                     data_source_id, from_schema, from_table, from_column,
                     to_schema, to_table, to_column
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    ds,
                    r.from_schema,
                    r.from_table,
                    r.from_column,
                    r.to_schema,
                    r.to_table,
                    r.to_column
                ],
            )
            .map_err(storage_err("insert vrel"))?;
        }
        tx.commit().map_err(storage_err("commit vrels"))?;
        Ok(())
    }

    /// Lists virtual foreign key relationships for a data source.
    pub fn list_virtual_relations(&self, ds_id: DataSourceId) -> Result<Vec<VirtualRelation>> {
        let ds = ds_id.to_string();
        let conn = self.read_conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT from_schema, from_table, from_column, to_schema, to_table, to_column
                 FROM virtual_relations WHERE data_source_id = ?1
                 ORDER BY from_schema, from_table, from_column",
            )
            .map_err(storage_err("prepare list vrels"))?;
        let rows = stmt
            .query_map(params![ds], |row| {
                Ok(VirtualRelation {
                    from_schema: row.get(0)?,
                    from_table: row.get(1)?,
                    from_column: row.get(2)?,
                    to_schema: row.get(3)?,
                    to_table: row.get(4)?,
                    to_column: row.get(5)?,
                })
            })
            .map_err(storage_err("query vrels"))?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(storage_err("read vrel"))
    }
}

/// Safely quotes user tokens for FTS5 prefix search (prevents FTS syntax errors).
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

fn storage_err<E: std::error::Error + Send + Sync + 'static>(
    ctx: &'static str,
) -> impl FnOnce(E) -> AppError {
    move |e| AppError::storage(format!("Catalog {ctx} failed: {e}")).with_source(e)
}

const fn level_str(level: IntrospectionLevel) -> &'static str {
    match level {
        IntrospectionLevel::Auto => "auto",
        IntrospectionLevel::Level1 => "level1",
        IntrospectionLevel::Level2 => "level2",
        IntrospectionLevel::Level3 => "level3",
    }
}

fn parse_level(s: &str) -> IntrospectionLevel {
    match s {
        "level1" => IntrospectionLevel::Level1,
        "level2" => IntrospectionLevel::Level2,
        "level3" => IntrospectionLevel::Level3,
        _ => IntrospectionLevel::Auto,
    }
}

const fn kind_to_str(kind: ObjectKind) -> &'static str {
    match kind {
        ObjectKind::Catalog => "catalog",
        ObjectKind::Schema => "schema",
        ObjectKind::Table => "table",
        ObjectKind::View => "view",
        ObjectKind::MaterializedView => "materialized_view",
        ObjectKind::Column => "column",
        ObjectKind::PrimaryKey => "primary_key",
        ObjectKind::ForeignKey => "foreign_key",
        ObjectKind::Index => "index",
        ObjectKind::Constraint => "constraint",
        ObjectKind::Function => "function",
        ObjectKind::Procedure => "procedure",
        ObjectKind::Trigger => "trigger",
        ObjectKind::Sequence => "sequence",
        ObjectKind::Type => "type",
        ObjectKind::Collection => "collection",
        ObjectKind::KeyNamespace => "key_namespace",
    }
}

fn str_to_kind(s: &str) -> ObjectKind {
    match s {
        "catalog" => ObjectKind::Catalog,
        "schema" => ObjectKind::Schema,
        "view" => ObjectKind::View,
        "materialized_view" => ObjectKind::MaterializedView,
        "column" => ObjectKind::Column,
        "primary_key" => ObjectKind::PrimaryKey,
        "foreign_key" => ObjectKind::ForeignKey,
        "index" => ObjectKind::Index,
        "constraint" => ObjectKind::Constraint,
        "function" => ObjectKind::Function,
        "procedure" => ObjectKind::Procedure,
        "trigger" => ObjectKind::Trigger,
        "sequence" => ObjectKind::Sequence,
        "type" => ObjectKind::Type,
        "collection" => ObjectKind::Collection,
        "key_namespace" => ObjectKind::KeyNamespace,
        _ => ObjectKind::Table,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fts5_search_and_fragment_refresh_work() {
        let store = CatalogStore::open_in_memory().unwrap();
        let ds_id = DataSourceId::new();

        store
            .upsert_schemas(
                ds_id,
                &[CachedSchema {
                    catalog_name: String::new(),
                    schema_name: "public".into(),
                    hidden: false,
                    level: IntrospectionLevel::Level2,
                }],
            )
            .unwrap();

        let id = store
            .upsert_table_detail(&ObjectDetailRecord {
                ds_id,
                catalog_name: "",
                schema_name: "public",
                name: "customer_orders",
                kind: ObjectKind::Table,
                row_estimate: Some(1200),
                comment: Some("Order ledger"),
                ddl_source: Some("CREATE TABLE customer_orders (id BIGINT PRIMARY KEY);"),
                level: IntrospectionLevel::Level3,
                columns: &[
                    CachedColumn {
                        ordinal: 1,
                        name: "id".into(),
                        data_type: "BIGINT".into(),
                        nullable: false,
                        primary_key: true,
                        default_expr: None,
                        is_generated: false,
                        comment: None,
                    },
                    CachedColumn {
                        ordinal: 2,
                        name: "total_cents".into(),
                        data_type: "INTEGER".into(),
                        nullable: false,
                        primary_key: false,
                        default_expr: Some("0".into()),
                        is_generated: false,
                        comment: None,
                    },
                ],
                indexes: &[CachedIndex {
                    name: "idx_orders_total".into(),
                    columns: vec!["total_cents".into()],
                    is_unique: false,
                    is_primary: false,
                }],
                foreign_keys: &[],
            })
            .unwrap();

        // FTS5 finds by table name and by column name!
        let hits = store.search_objects("cust", Some(ds_id), 20).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].object_name, "customer_orders");

        let col_hits = store
            .search_objects("total_cents", Some(ds_id), 20)
            .unwrap();
        assert_eq!(col_hits.len(), 1);

        let detail = store.get_table_detail(id).unwrap().unwrap();
        assert_eq!(detail.columns.len(), 2);
        assert_eq!(detail.indexes.len(), 1);
        assert_eq!(detail.object.row_estimate, Some(1200));

        // ForgetSchema clears objects and FTS index cleanly.
        store.forget_schema(ds_id, "public").unwrap();
        assert_eq!(store.count_objects(ds_id).unwrap(), 0);
        assert!(
            store
                .search_objects("cust", Some(ds_id), 20)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn fts_search_handles_5000_cached_tables_fast() {
        let store = CatalogStore::open_in_memory().unwrap();
        let ds_id = DataSourceId::new();
        {
            let mut conn = store.conn.lock();
            let tx = conn.transaction().unwrap();
            let ds = ds_id.to_string();
            for i in 0..5000 {
                let name = format!("ledger_table_{i:04}");
                tx.execute(
                    "INSERT INTO db_objects (data_source_id, catalog_name, schema_name, object_name, object_kind, level)
                     VALUES (?1, '', 'public', ?2, 'table', 'level1')",
                    params![ds, name],
                )
                .unwrap();
                let oid = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO catalog_fts (data_source_id, object_id, schema_name, object_name, object_kind, detail_text)
                     VALUES (?1, ?2, 'public', ?3, 'table', 'id created_at')",
                    params![ds, oid, name],
                )
                .unwrap();
            }
            tx.commit().unwrap();
        }
        assert_eq!(store.count_objects(ds_id).unwrap(), 5000);
        let t0 = std::time::Instant::now();
        let hits = store
            .search_objects("ledger_table_499", Some(ds_id), 20)
            .unwrap();
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(hits.len(), 10);
        assert!(elapsed_ms < 50.0, "FTS5 search too slow: {elapsed_ms} ms");
    }

    #[test]
    fn list_schemas_recovers_from_db_objects_and_l1_preserves_l2_columns() {
        let store = CatalogStore::open_in_memory().unwrap();
        let ds_id = DataSourceId::new();

        // Write an L2 table WITHOUT populating the `schemas` table (simulating interrupted sync).
        let id = store
            .upsert_table_detail(&ObjectDetailRecord {
                ds_id,
                catalog_name: "",
                schema_name: "esb_main",
                name: "tr_saleshead",
                kind: ObjectKind::Table,
                row_estimate: Some(500),
                comment: None,
                ddl_source: Some("CREATE TABLE tr_saleshead (id BIGINT);"),
                level: IntrospectionLevel::Level2,
                columns: &[CachedColumn {
                    ordinal: 1,
                    name: "sales_num".into(),
                    data_type: "VARCHAR".into(),
                    nullable: false,
                    primary_key: false,
                    default_expr: None,
                    is_generated: false,
                    comment: None,
                }],
                indexes: &[],
                foreign_keys: &[],
            })
            .unwrap();

        // Fallback recovers `esb_main` immediately!
        let schemas = store.list_schemas(ds_id).unwrap();
        assert_eq!(schemas.len(), 1);
        assert_eq!(schemas[0].schema_name, "esb_main");

        // Subsequent L1 refresh must preserve existing L2 level, columns, and FTS column hits.
        store
            .upsert_table_details_batch(&[ObjectDetailRecord {
                ds_id,
                catalog_name: "",
                schema_name: "esb_main",
                name: "tr_saleshead",
                kind: ObjectKind::Table,
                row_estimate: Some(600),
                comment: None,
                ddl_source: None,
                level: IntrospectionLevel::Level1,
                columns: &[],
                indexes: &[],
                foreign_keys: &[],
            }])
            .unwrap();

        let detail = store.get_table_detail(id).unwrap().unwrap();
        assert_eq!(detail.object.level, IntrospectionLevel::Level2);
        assert_eq!(detail.object.row_estimate, Some(600));
        assert_eq!(detail.columns.len(), 1);
        assert_eq!(
            store
                .search_objects("sales_num", Some(ds_id), 10)
                .unwrap()
                .len(),
            1
        );

        // Verify indexed `count_schemas`, `list_visible_schemas`, and `prune_hidden_objects`.
        store
            .upsert_schemas(
                ds_id,
                &[
                    CachedSchema {
                        catalog_name: String::new(),
                        schema_name: "esb_main".into(),
                        hidden: false,
                        level: IntrospectionLevel::Level2,
                    },
                    CachedSchema {
                        catalog_name: String::new(),
                        schema_name: "hidden_tenant".into(),
                        hidden: true,
                        level: IntrospectionLevel::Level1,
                    },
                ],
            )
            .unwrap();
        store
            .upsert_table_detail(&ObjectDetailRecord {
                ds_id,
                catalog_name: "",
                schema_name: "hidden_tenant",
                name: "old_temp",
                kind: ObjectKind::Table,
                row_estimate: None,
                comment: None,
                ddl_source: None,
                level: IntrospectionLevel::Level1,
                columns: &[],
                indexes: &[],
                foreign_keys: &[],
            })
            .unwrap();

        assert_eq!(store.count_schemas(ds_id).unwrap(), (1, 2));
        let vis = store.list_visible_schemas(ds_id, None).unwrap();
        assert_eq!(vis.len(), 1);
        assert_eq!(vis[0].schema_name, "esb_main");

        let pruned = store.prune_hidden_objects(ds_id).unwrap();
        assert_eq!(pruned, 1);
        assert!(
            store
                .search_objects("old_temp", Some(ds_id), 10)
                .unwrap()
                .is_empty()
        );
        assert_eq!(store.count_objects(ds_id).unwrap(), 1);
    }
}
