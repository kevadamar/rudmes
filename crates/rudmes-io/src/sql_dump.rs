//! Built-in Pure-Rust Streaming SQL Dumper (zero external CLI required).
//!
//! Streams DDL + chunked `INSERT` statements directly to a `0600` `BufWriter<File>`
//! in O(1) RAM using an isolated read-only consistent snapshot (`REPEATABLE READ`),
//! supporting MySQL/MariaDB, PostgreSQL, and SQLite with real-time progress and
//! instant mid-dump cancellation.

use crate::dump::{DumpProgress, SqlDumpOptions};
use rudmes_core::{
    AppError, DataSourceConfig, DialectId, IntrospectionLevel, ObjectKind, Result, SqlValue,
    quote_ident,
};
use rudmes_driver::{DatabaseDriver, ObjectSummary, SessionHandle};
use std::collections::HashSet;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::time::Instant;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const MULTI_ROW_BATCH_SIZE: usize = 100;

/// Runs a pure-Rust streaming `.sql` dump over `session` directly to `options.output_path`.
pub async fn run_builtin_sql_dump(
    config: &DataSourceConfig,
    driver: &dyn DatabaseDriver,
    session: &dyn SessionHandle,
    options: &SqlDumpOptions,
    cancel: CancellationToken,
    progress_tx: mpsc::Sender<DumpProgress>,
) -> Result<DumpProgress> {
    let start = Instant::now();
    let dialect = config.dialect;
    let out_path = options.output_path.clone();

    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| AppError::storage(format!("Failed to create output directory: {e}")))?;
    }

    let target_schema = resolve_target_schema(config, options, driver, session).await?;
    let all_objects = driver
        .introspector()
        .list_objects(session, &target_schema, IntrospectionLevel::Level1)
        .await?;

    let table_filter: HashSet<String> = options
        .tables
        .iter()
        .map(|t| t.to_ascii_lowercase())
        .collect();

    let tables: Vec<ObjectSummary> = all_objects
        .iter()
        .filter(|o| {
            matches!(o.kind, ObjectKind::Table)
                && (table_filter.is_empty() || table_filter.contains(&o.name.to_ascii_lowercase()))
        })
        .cloned()
        .collect();

    let views: Vec<ObjectSummary> = if options.include_views && options.mode.include_structure() {
        all_objects
            .iter()
            .filter(|o| {
                matches!(o.kind, ObjectKind::View | ObjectKind::MaterializedView)
                    && (table_filter.is_empty()
                        || table_filter.contains(&o.name.to_ascii_lowercase()))
            })
            .cloned()
            .collect()
    } else {
        Vec::new()
    };

    let total_tables = tables.len();
    let file = File::create(&out_path)
        .map_err(|e| AppError::storage(format!("Failed to create dump file: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&out_path, std::fs::Permissions::from_mode(0o600));
    }
    let mut writer = CountingWriter::new(BufWriter::with_capacity(64 * 1024, file));

    // Write clean SQL header (zero secrets).
    writer.write_str(&format!(
        "-- rudmes SQL Dump (Built-in Streaming Engine)\n\
         -- Dialect : {}\n\
         -- Schema  : {}\n\
         -- Mode    : {}\n\
         -- Tables  : {}\n\n",
        dialect.display_name(),
        target_schema,
        options.mode.label(),
        total_tables
    ))?;

    if options.disable_fk_checks {
        match dialect {
            DialectId::MySql | DialectId::MariaDb | DialectId::TiDb | DialectId::SingleStore => {
                writer.write_str("SET FOREIGN_KEY_CHECKS = 0;\n")?;
            }
            DialectId::PostgreSql | DialectId::CockroachDb | DialectId::Greenplum => {
                writer.write_str("SET session_replication_role = 'replica';\n")?;
            }
            DialectId::Sqlite => {
                writer.write_str("PRAGMA foreign_keys = OFF;\n")?;
            }
            _ => {}
        }
    }
    if options.mode.include_data() {
        match dialect {
            DialectId::MySql | DialectId::MariaDb | DialectId::TiDb | DialectId::SingleStore => {
                writer.write_str("SET NAMES utf8mb4;\n")?;
            }
            DialectId::PostgreSql | DialectId::CockroachDb | DialectId::Greenplum => {
                writer.write_str("BEGIN;\n")?;
            }
            DialectId::Sqlite => {
                writer.write_str("BEGIN TRANSACTION;\n")?;
            }
            _ => {}
        }
    }
    writer.write_str("\n")?;

    // Open a consistent read-only snapshot on the DB server (zero table locks!).
    let mut snapshot_active = false;
    if options.single_transaction && options.mode.include_data() {
        snapshot_active = begin_consistent_snapshot(dialect, session).await;
    }

    let mut total_rows = 0u64;
    for (idx, tbl) in tables.iter().enumerate() {
        if cancel.is_cancelled() {
            if snapshot_active {
                end_consistent_snapshot(session).await;
            }
            drop(writer);
            let _ = std::fs::remove_file(&out_path);
            let prog = cancelled_progress(
                idx,
                total_tables,
                total_rows,
                start.elapsed().as_secs_f64() * 1000.0,
                out_path,
            );
            let _ = progress_tx.send(prog.clone()).await;
            return Ok(prog);
        }

        let _ = progress_tx.try_send(DumpProgress {
            stage: format!("Dumping table {}/{total_tables}: {}", idx + 1, tbl.name),
            current_table: Some(tbl.name.clone()),
            table_index: idx + 1,
            total_tables,
            rows_written: total_rows,
            bytes_written: writer.bytes_written(),
            elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
            done: false,
            cancelled: false,
            error: None,
            output_path: out_path.clone(),
        });

        let q_tbl = qualified_table_sql(dialect, &target_schema, &tbl.name);

        if options.mode.include_structure() {
            writer.write_str(&format!("-- Table: {}\n", tbl.name))?;
            if options.drop_table_if_exists {
                writer.write_str(&format!("DROP TABLE IF EXISTS {q_tbl};\n"))?;
            }
            let ddl = fetch_table_ddl(dialect, driver, session, &target_schema, &tbl.name).await?;
            writer.write_str(ddl.trim_end())?;
            if !ddl.trim_end().ends_with(';') {
                writer.write_str(";")?;
            }
            writer.write_str("\n\n")?;
        }

        if options.mode.include_data() {
            let select_sql = match options.row_limit_per_table {
                Some(lim) if lim > 0 => format!("SELECT * FROM {q_tbl} LIMIT {lim}"),
                _ => format!("SELECT * FROM {q_tbl}"),
            };

            let (batch_tx, mut batch_rx) = mpsc::channel(16);
            let mut batch_fut = std::pin::pin!(session.execute_stream(&select_sql, &[], batch_tx));

            let mut col_names: Vec<String> = Vec::new();
            let mut pending_rows: Vec<Vec<SqlValue>> = Vec::with_capacity(MULTI_ROW_BATCH_SIZE);
            let mut stream_done = false;
            let mut stream_err: Option<AppError> = None;

            loop {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => {
                        let _ = session.cancel_handle().cancel().await;
                        if snapshot_active {
                            end_consistent_snapshot(session).await;
                        }
                        drop(writer);
                        let _ = std::fs::remove_file(&out_path);
                        let prog = cancelled_progress(
                            idx + 1,
                            total_tables,
                            total_rows,
                            start.elapsed().as_secs_f64() * 1000.0,
                            out_path,
                        );
                        let _ = progress_tx.send(prog.clone()).await;
                        return Ok(prog);
                    }
                    res = &mut batch_fut, if !stream_done => {
                        stream_done = true;
                        if let Err(e) = res {
                            stream_err = Some(e);
                        }
                    }
                    maybe_batch = batch_rx.recv() => {
                        let Some(item) = maybe_batch else {
                            break;
                        };
                        match item {
                            Ok(batch) => {
                                if col_names.is_empty() && !batch.columns.is_empty() {
                                    col_names = batch.columns.iter().map(|c| c.name.clone()).collect();
                                }
                                for row in batch.rows {
                                    pending_rows.push(row);
                                    total_rows += 1;
                                    let chunk_cap = if options.multi_row_insert {
                                        MULTI_ROW_BATCH_SIZE
                                    } else {
                                        1
                                    };
                                    if pending_rows.len() >= chunk_cap {
                                        write_insert_chunk(
                                            &mut writer,
                                            dialect,
                                            &q_tbl,
                                            &col_names,
                                            &pending_rows,
                                        )?;
                                        pending_rows.clear();
                                    }
                                }
                                let _ = progress_tx.try_send(DumpProgress {
                                    stage: format!("Dumping table {}/{total_tables}: {}", idx + 1, tbl.name),
                                    current_table: Some(tbl.name.clone()),
                                    table_index: idx + 1,
                                    total_tables,
                                    rows_written: total_rows,
                                    bytes_written: writer.bytes_written(),
                                    elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
                                    done: false,
                                    cancelled: false,
                                    error: None,
                                    output_path: out_path.clone(),
                                });
                            }
                            Err(e) => {
                                stream_err = Some(e);
                                break;
                            }
                        }
                    }
                }
            }

            if let Some(err) = stream_err {
                if snapshot_active {
                    end_consistent_snapshot(session).await;
                }
                return Err(err);
            }
            if !pending_rows.is_empty() {
                write_insert_chunk(&mut writer, dialect, &q_tbl, &col_names, &pending_rows)?;
            }
            writer.write_str("\n")?;
        }
    }

    // Dump views after tables so view dependencies resolve cleanly on restore.
    for view in &views {
        if cancel.is_cancelled() {
            break;
        }
        if let Ok(ddl) = fetch_view_ddl(dialect, session, &target_schema, &view.name).await
            && !ddl.trim().is_empty()
        {
            let q_view = qualified_table_sql(dialect, &target_schema, &view.name);
            writer.write_str(&format!("-- View: {}\n", view.name))?;
            if options.drop_table_if_exists {
                writer.write_str(&format!("DROP VIEW IF EXISTS {q_view};\n"))?;
            }
            writer.write_str(ddl.trim_end())?;
            if !ddl.trim_end().ends_with(';') {
                writer.write_str(";")?;
            }
            writer.write_str("\n\n")?;
        }
    }

    if snapshot_active {
        end_consistent_snapshot(session).await;
    }

    if options.mode.include_data() {
        match dialect {
            DialectId::PostgreSql | DialectId::CockroachDb | DialectId::Greenplum => {
                writer.write_str("COMMIT;\n")?;
            }
            DialectId::Sqlite => {
                writer.write_str("COMMIT;\n")?;
            }
            _ => {}
        }
    }
    if options.disable_fk_checks {
        match dialect {
            DialectId::MySql | DialectId::MariaDb | DialectId::TiDb | DialectId::SingleStore => {
                writer.write_str("SET FOREIGN_KEY_CHECKS = 1;\n")?;
            }
            DialectId::PostgreSql | DialectId::CockroachDb | DialectId::Greenplum => {
                writer.write_str("SET session_replication_role = 'origin';\n")?;
            }
            DialectId::Sqlite => {
                writer.write_str("PRAGMA foreign_keys = ON;\n")?;
            }
            _ => {}
        }
    }
    writer.flush()?;

    let prog = DumpProgress {
        stage: format!("Dump completed ({total_tables} tables, {total_rows} rows)"),
        current_table: None,
        table_index: total_tables,
        total_tables,
        rows_written: total_rows,
        bytes_written: writer.bytes_written(),
        elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
        done: true,
        cancelled: false,
        error: None,
        output_path: out_path,
    };
    let _ = progress_tx.send(prog.clone()).await;
    Ok(prog)
}

async fn resolve_target_schema(
    config: &DataSourceConfig,
    options: &SqlDumpOptions,
    driver: &dyn DatabaseDriver,
    session: &dyn SessionHandle,
) -> Result<String> {
    if let Some(sc) = options
        .schema
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(sc.to_string());
    }
    if let Some(db) = config
        .database
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(db.to_string());
    }
    match config.dialect {
        DialectId::Sqlite => Ok("main".to_string()),
        DialectId::PostgreSql | DialectId::CockroachDb => Ok("public".to_string()),
        _ => {
            let schemas = driver.introspector().list_schemas(session).await?;
            schemas
                .into_iter()
                .next()
                .map(|s| s.schema_name)
                .ok_or_else(|| AppError::config("No schema available to dump on this data source"))
        }
    }
}

async fn begin_consistent_snapshot(dialect: DialectId, session: &dyn SessionHandle) -> bool {
    match dialect {
        DialectId::MySql | DialectId::MariaDb | DialectId::TiDb | DialectId::SingleStore => {
            let _ = session
                .execute(
                    "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
                    &[],
                )
                .await;
            session
                .execute("START TRANSACTION WITH CONSISTENT SNAPSHOT", &[])
                .await
                .is_ok()
        }
        DialectId::PostgreSql | DialectId::CockroachDb | DialectId::Greenplum => session
            .execute(
                "BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY",
                &[],
            )
            .await
            .is_ok(),
        DialectId::Sqlite => session.execute("BEGIN DEFERRED", &[]).await.is_ok(),
        _ => false,
    }
}

async fn end_consistent_snapshot(session: &dyn SessionHandle) {
    let _ = session.execute("COMMIT", &[]).await;
}

async fn fetch_table_ddl(
    dialect: DialectId,
    driver: &dyn DatabaseDriver,
    session: &dyn SessionHandle,
    schema: &str,
    table: &str,
) -> Result<String> {
    match dialect {
        DialectId::MySql | DialectId::MariaDb | DialectId::TiDb | DialectId::SingleStore => {
            let qs = quote_ident(dialect, schema);
            let qt = quote_ident(dialect, table);
            if let Ok(res) = session
                .execute(&format!("SHOW CREATE TABLE {qs}.{qt}"), &[])
                .await
                && let Some(ddl) = res
                    .rows
                    .first()
                    .and_then(|r| r.get(1))
                    .map(SqlValue::to_display_string)
                    .filter(|s| !s.trim().is_empty())
            {
                return Ok(ddl);
            }
        }
        DialectId::Sqlite => {
            if let Ok(res) = session
                .execute(
                    "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1 AND sql IS NOT NULL",
                    &[SqlValue::Text(table.to_string())],
                )
                .await
                && let Some(mut ddl) = res
                    .rows
                    .first()
                    .and_then(|r| r.first())
                    .map(SqlValue::to_display_string)
                    .filter(|s| !s.trim().is_empty())
            {
                if !ddl.trim_end().ends_with(';') {
                    ddl.push(';');
                }
                if let Ok(idx_res) = session
                    .execute(
                        "SELECT sql FROM sqlite_master WHERE type = 'index' AND tbl_name = ?1 AND sql IS NOT NULL",
                        &[SqlValue::Text(table.to_string())],
                    )
                    .await
                {
                    for row in idx_res.rows {
                        if let Some(idx_sql) = row.first().map(SqlValue::to_display_string)
                            && !idx_sql.trim().is_empty()
                        {
                            ddl.push('\n');
                            ddl.push_str(idx_sql.trim());
                            if !idx_sql.trim_end().ends_with(';') {
                                ddl.push(';');
                            }
                        }
                    }
                }
                return Ok(ddl);
            }
        }
        _ => {}
    }

    let detail = driver
        .introspector()
        .introspect_object(
            session,
            schema,
            table,
            ObjectKind::Table,
            IntrospectionLevel::Level3,
        )
        .await?;
    let mut ddl = detail
        .ddl_source
        .clone()
        .unwrap_or_else(|| driver.ddl_generator().generate_create_table(&detail));
    if !ddl.trim_end().ends_with(';') {
        ddl.push(';');
    }
    for idx in &detail.indexes {
        if idx.is_primary || idx.columns.is_empty() {
            continue;
        }
        let uniq = if idx.is_unique { "UNIQUE " } else { "" };
        let cols = idx
            .columns
            .iter()
            .map(|c| quote_ident(dialect, c))
            .collect::<Vec<_>>()
            .join(", ");
        let q_tbl = qualified_table_sql(dialect, schema, table);
        let q_idx = quote_ident(dialect, &idx.name);
        ddl.push_str(&format!(
            "\nCREATE {uniq}INDEX {q_idx} ON {q_tbl} ({cols});"
        ));
    }
    Ok(ddl)
}

async fn fetch_view_ddl(
    dialect: DialectId,
    session: &dyn SessionHandle,
    schema: &str,
    view: &str,
) -> Result<String> {
    match dialect {
        DialectId::MySql | DialectId::MariaDb | DialectId::TiDb | DialectId::SingleStore => {
            let qs = quote_ident(dialect, schema);
            let qv = quote_ident(dialect, view);
            let res = session
                .execute(&format!("SHOW CREATE VIEW {qs}.{qv}"), &[])
                .await?;
            Ok(res
                .rows
                .first()
                .and_then(|r| r.get(1))
                .map(SqlValue::to_display_string)
                .unwrap_or_default())
        }
        DialectId::PostgreSql | DialectId::CockroachDb => {
            let res = session
                .execute(
                    "SELECT pg_get_viewdef(c.oid, true)
                     FROM pg_catalog.pg_class c
                     JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                     WHERE n.nspname = $1 AND c.relname = $2",
                    &[
                        SqlValue::Text(schema.to_string()),
                        SqlValue::Text(view.to_string()),
                    ],
                )
                .await?;
            let body = res
                .rows
                .first()
                .and_then(|r| r.first())
                .map(SqlValue::to_display_string)
                .unwrap_or_default();
            if body.trim().is_empty() {
                Ok(String::new())
            } else {
                let qv = qualified_table_sql(dialect, schema, view);
                Ok(format!("CREATE OR REPLACE VIEW {qv} AS\n{body}"))
            }
        }
        DialectId::Sqlite => {
            let res = session
                .execute(
                    "SELECT sql FROM sqlite_master WHERE type = 'view' AND name = ?1 AND sql IS NOT NULL",
                    &[SqlValue::Text(view.to_string())],
                )
                .await?;
            Ok(res
                .rows
                .first()
                .and_then(|r| r.first())
                .map(SqlValue::to_display_string)
                .unwrap_or_default())
        }
        _ => Ok(String::new()),
    }
}

fn qualified_table_sql(dialect: DialectId, schema: &str, table: &str) -> String {
    if matches!(dialect, DialectId::Sqlite) || schema.is_empty() {
        quote_ident(dialect, table)
    } else {
        format!(
            "{}.{}",
            quote_ident(dialect, schema),
            quote_ident(dialect, table)
        )
    }
}

fn write_insert_chunk<W: Write>(
    writer: &mut CountingWriter<W>,
    dialect: DialectId,
    q_table: &str,
    columns: &[String],
    rows: &[Vec<SqlValue>],
) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let col_clause = if columns.is_empty() {
        String::new()
    } else {
        let cols: Vec<String> = columns.iter().map(|c| quote_ident(dialect, c)).collect();
        format!(" ({})", cols.join(", "))
    };

    writer.write_str(&format!("INSERT INTO {q_table}{col_clause} VALUES"))?;
    for (r_ix, row) in rows.iter().enumerate() {
        if r_ix > 0 {
            writer.write_str(",")?;
        }
        if rows.len() > 1 {
            writer.write_str("\n  (")?;
        } else {
            writer.write_str(" (")?;
        }
        for (c_ix, val) in row.iter().enumerate() {
            if c_ix > 0 {
                writer.write_str(", ")?;
            }
            writer.write_str(&format_sql_literal(dialect, val))?;
        }
        writer.write_str(")")?;
    }
    writer.write_str(";\n")?;
    Ok(())
}

/// Formats a [`SqlValue`] into a dialect-safe SQL literal for `.sql` dump files.
#[must_use]
pub fn format_sql_literal(dialect: DialectId, val: &SqlValue) -> String {
    match val {
        SqlValue::Null => "NULL".to_string(),
        SqlValue::Bool(b) => match dialect {
            DialectId::Sqlite => {
                if *b {
                    "1".to_string()
                } else {
                    "0".to_string()
                }
            }
            _ => {
                if *b {
                    "TRUE".to_string()
                } else {
                    "FALSE".to_string()
                }
            }
        },
        SqlValue::I64(n) => n.to_string(),
        SqlValue::F64(f) => {
            if f.is_finite() {
                f.to_string()
            } else {
                "NULL".to_string()
            }
        }
        SqlValue::Decimal(d) => d.clone(),
        SqlValue::Bytes(bytes) => {
            let mut hex = String::with_capacity(bytes.len() * 2);
            for b in bytes {
                use std::fmt::Write as _;
                let _ = write!(&mut hex, "{b:02X}");
            }
            match dialect {
                DialectId::PostgreSql | DialectId::CockroachDb => format!("'\\x{hex}'::bytea"),
                _ => format!("X'{hex}'"),
            }
        }
        other => {
            let raw = other.to_display_string();
            escape_sql_string(dialect, &raw)
        }
    }
}

fn escape_sql_string(dialect: DialectId, raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('\'');
    let mysql_family = matches!(
        dialect,
        DialectId::MySql | DialectId::MariaDb | DialectId::TiDb | DialectId::SingleStore
    );
    for ch in raw.chars() {
        match ch {
            '\'' => out.push_str("''"),
            '\\' if mysql_family => out.push_str("\\\\"),
            '\n' if mysql_family => out.push_str("\\n"),
            '\r' if mysql_family => out.push_str("\\r"),
            '\0' if mysql_family => out.push_str("\\0"),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

fn cancelled_progress(
    table_index: usize,
    total_tables: usize,
    rows_written: u64,
    elapsed_ms: f64,
    output_path: std::path::PathBuf,
) -> DumpProgress {
    DumpProgress {
        stage: "Dump cancelled".to_string(),
        current_table: None,
        table_index,
        total_tables,
        rows_written,
        bytes_written: 0,
        elapsed_ms,
        done: true,
        cancelled: true,
        error: Some("Dump cancelled by user — partial file removed".into()),
        output_path,
    }
}

struct CountingWriter<W: Write> {
    inner: W,
    written: u64,
}

impl<W: Write> CountingWriter<W> {
    fn new(inner: W) -> Self {
        Self { inner, written: 0 }
    }

    fn write_str(&mut self, s: &str) -> Result<()> {
        self.inner
            .write_all(s.as_bytes())
            .map_err(|e| AppError::storage(format!("Failed writing SQL dump: {e}")))?;
        self.written += s.len() as u64;
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        self.inner
            .flush()
            .map_err(|e| AppError::storage(format!("Failed flushing SQL dump: {e}")))
    }

    const fn bytes_written(&self) -> u64 {
        self.written
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dump::DumpContentMode;
    use rudmes_driver::ConnectContext;
    use rudmes_driver_sqlite::SqliteDriver;

    #[tokio::test]
    async fn sqlite_builtin_sql_dump_roundtrip_and_modes_work_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let src_db = dir.path().join("source.sqlite");
        let dump_file = dir.path().join("dump.sql");
        let ddl_only_file = dir.path().join("ddl_only.sql");

        let mut cfg = DataSourceConfig::new("test-sqlite", DialectId::Sqlite);
        cfg.file_path = Some(src_db.to_string_lossy().into_owned());

        let driver = SqliteDriver::new();
        let session = driver
            .connect(ConnectContext {
                config: cfg.clone(),
                password: None,
                ssh_secret: None,
                effective_host: String::new(),
                effective_port: 0,
                host_key_prompt: None,
            })
            .await
            .unwrap();

        session
            .execute(
                "CREATE TABLE products (id INTEGER PRIMARY KEY, code TEXT NOT NULL, name TEXT, price REAL)",
                &[],
            )
            .await
            .unwrap();
        session
            .execute("CREATE INDEX idx_products_code ON products (code)", &[])
            .await
            .unwrap();
        session
            .execute(
                "CREATE VIEW v_products AS SELECT id, code, name FROM products",
                &[],
            )
            .await
            .unwrap();
        session
            .execute(
                "INSERT INTO products VALUES (1, '00123', 'O''Brien Coffee', 12.5), (2, '00456', NULL, 25.0)",
                &[],
            )
            .await
            .unwrap();

        // 1. Full Structure + Data dump
        let opts = SqlDumpOptions::default_for(&cfg, None, Vec::new(), dump_file.clone());
        let (tx, _rx) = mpsc::channel(32);
        let cancel = CancellationToken::new();
        let res = run_builtin_sql_dump(&cfg, &driver, session.as_ref(), &opts, cancel, tx)
            .await
            .unwrap();
        assert!(res.done);
        assert!(!res.cancelled);
        assert!(res.error.is_none());
        assert_eq!(res.rows_written, 2);
        assert!(res.bytes_written > 100);

        let sql_dump = std::fs::read_to_string(&dump_file).unwrap();
        assert!(sql_dump.contains("DROP TABLE IF EXISTS \"products\";"));
        assert!(sql_dump.contains("CREATE TABLE products"));
        assert!(sql_dump.contains("CREATE INDEX idx_products_code"));
        assert!(sql_dump.contains("CREATE VIEW v_products"));
        assert!(sql_dump.contains("'00123'"));
        assert!(sql_dump.contains("'O''Brien Coffee'"));
        assert!(sql_dump.contains("NULL"));

        // Verify the generated .sql file restores cleanly into a brand-new SQLite database!
        let restored = rusqlite::Connection::open_in_memory().unwrap();
        restored.execute_batch(&sql_dump).unwrap();
        let (code, name): (String, String) = restored
            .query_row("SELECT code, name FROM v_products WHERE id = 1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(code, "00123");
        assert_eq!(name, "O'Brien Coffee");

        // 2. Structure-only dump omits INSERT statements.
        let mut ddl_opts =
            SqlDumpOptions::default_for(&cfg, None, Vec::new(), ddl_only_file.clone());
        ddl_opts.mode = DumpContentMode::StructureOnly;
        let (tx2, _rx2) = mpsc::channel(16);
        let res2 = run_builtin_sql_dump(
            &cfg,
            &driver,
            session.as_ref(),
            &ddl_opts,
            CancellationToken::new(),
            tx2,
        )
        .await
        .unwrap();
        assert_eq!(res2.rows_written, 0);
        let ddl_sql = std::fs::read_to_string(&ddl_only_file).unwrap();
        assert!(ddl_sql.contains("CREATE TABLE products"));
        assert!(!ddl_sql.contains("INSERT INTO"));

        // 3. Pre-cancelled dump cleans up partial file cleanly.
        let cancelled_file = dir.path().join("cancelled.sql");
        let cancel_opts =
            SqlDumpOptions::default_for(&cfg, None, Vec::new(), cancelled_file.clone());
        let tok = CancellationToken::new();
        tok.cancel();
        let (tx3, _rx3) = mpsc::channel(16);
        let res3 = run_builtin_sql_dump(&cfg, &driver, session.as_ref(), &cancel_opts, tok, tx3)
            .await
            .unwrap();
        assert!(res3.cancelled);
        assert!(!cancelled_file.exists());
    }
}
