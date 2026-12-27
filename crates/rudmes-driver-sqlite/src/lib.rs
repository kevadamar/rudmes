//! Native SQLite3 driver (`rusqlite`) running on a dedicated blocking worker thread
//! per database handle with `InterruptHandle` cancellation (`P1-08`).

#![forbid(unsafe_code)]

use async_trait::async_trait;
use rudmes_core::{
    AppError, ColumnMeta, DialectId, ErrorCode, IntrospectionLevel, ObjectKind, Result, SqlValue,
    quote_ident,
};
use rudmes_driver::{
    CancelHandle, CatalogIntrospector, ConnectContext, DatabaseDriver, DdlGenerator,
    DiagnosticsReport, ExplainNode, ExplainProvider, ObjectSummary, QueryBatch, QueryResult,
    SchemaInfo, SessionHandle, TableDetailInfo, TypeSystem,
};
use rudmes_storage::{CachedColumn, CachedForeignKey, CachedIndex};
use rusqlite::types::{Value as SqliteVal, ValueRef};
use rusqlite::{Connection, InterruptHandle};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use tokio::sync::{mpsc, oneshot};

const STREAM_CHUNK_ROWS: usize = 500;

/// SQLite driver supporting local files (`.sqlite`/`.sqlite3`/`.db`) and `:memory:`.
#[derive(Debug, Default)]
pub struct SqliteDriver {
    types: SqliteTypeSystem,
    introspector: SqliteIntrospector,
    ddl: SqliteDdlGenerator,
    explain: SqliteExplainProvider,
}

impl SqliteDriver {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl DatabaseDriver for SqliteDriver {
    fn dialect(&self) -> DialectId {
        DialectId::Sqlite
    }

    async fn connect(&self, ctx: ConnectContext) -> Result<Arc<dyn SessionHandle>> {
        let path = ctx
            .config
            .file_path
            .clone()
            .or_else(|| ctx.config.database.clone())
            .unwrap_or_else(|| ":memory:".to_string());

        let (ready_tx, ready_rx) = oneshot::channel();
        let (cmd_tx, mut cmd_rx) = mpsc::channel::<SqliteCmd>(32);
        let alive = Arc::new(AtomicBool::new(true));
        let worker_alive = alive.clone();
        let path_clone = path.clone();

        std::thread::Builder::new()
            .name("rudmes-sqlite".to_string())
            .spawn(move || {
                let opened = if path_clone == ":memory:" {
                    Connection::open_in_memory()
                } else {
                    Connection::open(&path_clone)
                };
                let conn = match opened {
                    Ok(c) => c,
                    Err(e) => {
                        worker_alive.store(false, Ordering::SeqCst);
                        let _ = ready_tx.send(Err(AppError::new(
                            ErrorCode::Connection,
                            format!("Failed to open SQLite database '{path_clone}': {e}"),
                        )
                        .with_source(e)));
                        return;
                    }
                };
                let _ = conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;");
                let interrupt = conn.get_interrupt_handle();
                if ready_tx.send(Ok(interrupt)).is_err() {
                    worker_alive.store(false, Ordering::SeqCst);
                    return;
                }

                while let Some(cmd) = cmd_rx.blocking_recv() {
                    match cmd {
                        SqliteCmd::Ping { reply } => {
                            let start = Instant::now();
                            let ver: std::result::Result<String, _> =
                                conn.query_row("SELECT sqlite_version()", [], |r| r.get(0));
                            let res = ver
                                .map(|v| DiagnosticsReport {
                                    server_version: format!("SQLite {v}"),
                                    latency_ms: start.elapsed().as_secs_f64() * 1000.0,
                                    tls_active: false,
                                    current_database: Some(path_clone.clone()),
                                })
                                .map_err(map_sqlite_err);
                            let _ = reply.send(res);
                        }
                        SqliteCmd::Execute { sql, params, reply } => {
                            let _ = reply.send(exec_collect(&conn, &sql, &params));
                        }
                        SqliteCmd::Stream {
                            sql,
                            params,
                            batch_tx,
                            done,
                        } => {
                            let res = exec_stream(&conn, &sql, &params, &batch_tx);
                            let _ = done.send(res);
                        }
                        SqliteCmd::SetReadOnly { read_only, reply } => {
                            let pragma = if read_only {
                                "PRAGMA query_only = ON;"
                            } else {
                                "PRAGMA query_only = OFF;"
                            };
                            let _ = reply.send(conn.execute_batch(pragma).map_err(map_sqlite_err));
                        }
                        SqliteCmd::Close { reply } => {
                            worker_alive.store(false, Ordering::SeqCst);
                            drop(conn);
                            let _ = reply.send(Ok(()));
                            break;
                        }
                    }
                }
                worker_alive.store(false, Ordering::SeqCst);
            })
            .map_err(|e| {
                AppError::new(
                    ErrorCode::Connection,
                    format!("Failed to spawn SQLite worker thread: {e}"),
                )
                .with_source(e)
            })?;

        let interrupt = ready_rx.await.map_err(|_| {
            AppError::new(ErrorCode::Connection, "SQLite worker exited during open")
        })??;

        Ok(Arc::new(SqliteSession {
            cmd_tx,
            interrupt: Arc::new(SqliteCancelHandle { interrupt }),
            alive,
        }))
    }

    fn type_system(&self) -> &dyn TypeSystem {
        &self.types
    }

    fn introspector(&self) -> &dyn CatalogIntrospector {
        &self.introspector
    }

    fn ddl_generator(&self) -> &dyn DdlGenerator {
        &self.ddl
    }

    fn explain_provider(&self) -> &dyn ExplainProvider {
        &self.explain
    }
}

/// Seeds an interactive sample SQLite database for the Onboarding *Try Demo DB* flow.
pub async fn seed_demo_database(session: &dyn SessionHandle) -> Result<()> {
    let statements = [
        "CREATE TABLE IF NOT EXISTS customers (
            id         INTEGER PRIMARY KEY AUTOINCREMENT,
            name       TEXT NOT NULL,
            email      TEXT NOT NULL UNIQUE,
            country    TEXT NOT NULL DEFAULT 'ID',
            created_at TEXT NOT NULL DEFAULT (datetime('now'))
        );",
        "CREATE TABLE IF NOT EXISTS products (
            id          INTEGER PRIMARY KEY AUTOINCREMENT,
            sku         TEXT NOT NULL UNIQUE,
            title       TEXT NOT NULL,
            price_cents INTEGER NOT NULL CHECK (price_cents >= 0),
            in_stock    INTEGER NOT NULL DEFAULT 1
        );",
        "CREATE TABLE IF NOT EXISTS orders (
            id          INTEGER PRIMARY KEY AUTOINCREMENT,
            customer_id INTEGER NOT NULL REFERENCES customers(id) ON DELETE CASCADE,
            status      TEXT NOT NULL DEFAULT 'paid',
            total_cents INTEGER NOT NULL,
            ordered_at  TEXT NOT NULL DEFAULT (datetime('now'))
        );",
        "CREATE TABLE IF NOT EXISTS order_items (
            id         INTEGER PRIMARY KEY AUTOINCREMENT,
            order_id   INTEGER NOT NULL REFERENCES orders(id) ON DELETE CASCADE,
            product_id INTEGER NOT NULL REFERENCES products(id),
            quantity   INTEGER NOT NULL,
            unit_cents INTEGER NOT NULL
        );",
        "CREATE INDEX IF NOT EXISTS idx_orders_customer ON orders(customer_id);",
        "CREATE VIEW IF NOT EXISTS v_customer_totals AS
            SELECT c.id, c.name, COUNT(o.id) AS order_count, COALESCE(SUM(o.total_cents), 0) AS lifetime_cents
            FROM customers c
            LEFT JOIN orders o ON o.customer_id = c.id
            GROUP BY c.id, c.name;",
        "INSERT OR IGNORE INTO customers (id, name, email, country) VALUES
            (1, 'Ayu Pratama', 'ayu@example.com', 'ID'),
            (2, 'Budi Santoso', 'budi@example.com', 'ID'),
            (3, 'Citra Wijaya', 'citra@example.com', 'SG');",
        "INSERT OR IGNORE INTO products (id, sku, title, price_cents, in_stock) VALUES
            (1, 'RD-PRO', 'rudmes Pro License', 4900, 1),
            (2, 'RD-TEAM', 'rudmes Team Seat', 1900, 1),
            (3, 'RD-KEY', 'Hardware Key', 5500, 1);",
        "INSERT OR IGNORE INTO orders (id, customer_id, status, total_cents) VALUES
            (1, 1, 'paid', 6800),
            (2, 2, 'paid', 4900),
            (3, 3, 'pending', 5500);",
        "INSERT OR IGNORE INTO order_items (id, order_id, product_id, quantity, unit_cents) VALUES
            (1, 1, 1, 1, 4900),
            (2, 1, 2, 1, 1900),
            (3, 2, 1, 1, 4900),
            (4, 3, 3, 1, 5500);",
    ];

    for sql in statements {
        let _ = session.execute(sql, &[]).await?;
    }
    Ok(())
}

enum SqliteCmd {
    Ping {
        reply: oneshot::Sender<Result<DiagnosticsReport>>,
    },
    Execute {
        sql: String,
        params: Vec<SqlValue>,
        reply: oneshot::Sender<Result<QueryResult>>,
    },
    Stream {
        sql: String,
        params: Vec<SqlValue>,
        batch_tx: mpsc::Sender<Result<QueryBatch>>,
        done: oneshot::Sender<Result<()>>,
    },
    SetReadOnly {
        read_only: bool,
        reply: oneshot::Sender<Result<()>>,
    },
    Close {
        reply: oneshot::Sender<Result<()>>,
    },
}

struct SqliteCancelHandle {
    interrupt: InterruptHandle,
}

#[async_trait]
impl CancelHandle for SqliteCancelHandle {
    async fn cancel(&self) -> Result<()> {
        self.interrupt.interrupt();
        Ok(())
    }
}

struct SqliteSession {
    cmd_tx: mpsc::Sender<SqliteCmd>,
    interrupt: Arc<SqliteCancelHandle>,
    alive: Arc<AtomicBool>,
}

#[async_trait]
impl SessionHandle for SqliteSession {
    fn dialect(&self) -> DialectId {
        DialectId::Sqlite
    }

    async fn ping(&self) -> Result<DiagnosticsReport> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(SqliteCmd::Ping { reply: tx })
            .await
            .map_err(|_| AppError::new(ErrorCode::Connection, "SQLite session closed"))?;
        rx.await
            .map_err(|_| AppError::new(ErrorCode::Connection, "SQLite worker dropped"))?
    }

    async fn execute(&self, sql: &str, params: &[SqlValue]) -> Result<QueryResult> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(SqliteCmd::Execute {
                sql: sql.to_string(),
                params: params.to_vec(),
                reply: tx,
            })
            .await
            .map_err(|_| AppError::new(ErrorCode::Connection, "SQLite session closed"))?;
        rx.await
            .map_err(|_| AppError::new(ErrorCode::Connection, "SQLite worker dropped"))?
    }

    async fn execute_stream(
        &self,
        sql: &str,
        params: &[SqlValue],
        tx: mpsc::Sender<Result<QueryBatch>>,
    ) -> Result<()> {
        let (done_tx, done_rx) = oneshot::channel();
        self.cmd_tx
            .send(SqliteCmd::Stream {
                sql: sql.to_string(),
                params: params.to_vec(),
                batch_tx: tx,
                done: done_tx,
            })
            .await
            .map_err(|_| AppError::new(ErrorCode::Connection, "SQLite session closed"))?;
        done_rx
            .await
            .map_err(|_| AppError::new(ErrorCode::Connection, "SQLite worker dropped"))?
    }

    async fn begin_transaction(&self) -> Result<()> {
        let _ = self.execute("BEGIN", &[]).await?;
        Ok(())
    }

    async fn commit(&self) -> Result<()> {
        let _ = self.execute("COMMIT", &[]).await?;
        Ok(())
    }

    async fn rollback(&self) -> Result<()> {
        let _ = self.execute("ROLLBACK", &[]).await?;
        Ok(())
    }

    async fn set_read_only(&self, read_only: bool) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(SqliteCmd::SetReadOnly {
                read_only,
                reply: tx,
            })
            .await
            .map_err(|_| AppError::new(ErrorCode::Connection, "SQLite session closed"))?;
        rx.await
            .map_err(|_| AppError::new(ErrorCode::Connection, "SQLite worker dropped"))?
    }

    fn cancel_handle(&self) -> Arc<dyn CancelHandle> {
        self.interrupt.clone()
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    async fn close(&self) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(SqliteCmd::Close { reply: tx })
            .await
            .is_ok()
        {
            let _ = rx.await;
        }
        self.alive.store(false, Ordering::SeqCst);
        Ok(())
    }
}

fn to_sqlite_params(params: &[SqlValue]) -> Vec<SqliteVal> {
    params
        .iter()
        .map(|v| match v {
            SqlValue::Null => SqliteVal::Null,
            SqlValue::Bool(b) => SqliteVal::Integer(i64::from(*b)),
            SqlValue::I64(n) => SqliteVal::Integer(*n),
            SqlValue::F64(x) => SqliteVal::Real(*x),
            SqlValue::Bytes(b) => SqliteVal::Blob(b.clone()),
            other => SqliteVal::Text(other.to_display_string()),
        })
        .collect()
}

fn from_sqlite_ref(v: ValueRef<'_>) -> SqlValue {
    match v {
        ValueRef::Null => SqlValue::Null,
        ValueRef::Integer(n) => SqlValue::I64(n),
        ValueRef::Real(x) => SqlValue::F64(x),
        ValueRef::Text(bytes) => SqlValue::Text(String::from_utf8_lossy(bytes).into_owned()),
        ValueRef::Blob(bytes) => SqlValue::Bytes(bytes.to_vec()),
    }
}

fn exec_collect(conn: &Connection, sql: &str, params: &[SqlValue]) -> Result<QueryResult> {
    let start = Instant::now();
    let mut stmt = conn.prepare(sql).map_err(map_sqlite_err)?;
    let col_count = stmt.column_count();
    let bound = to_sqlite_params(params);

    if col_count == 0 {
        let affected = stmt
            .execute(rusqlite::params_from_iter(bound))
            .map_err(map_sqlite_err)?;
        return Ok(QueryResult {
            columns: Vec::new(),
            rows: Vec::new(),
            affected_rows: Some(affected as u64),
            execution_ms: start.elapsed().as_secs_f64() * 1000.0,
        });
    }

    let columns: Vec<ColumnMeta> = (0..col_count)
        .map(|i| {
            let name = stmt.column_name(i).unwrap_or("").to_string();
            ColumnMeta::new(name, "ANY", true, false, (i + 1) as u32)
        })
        .collect();

    let mut rows_iter = stmt
        .query(rusqlite::params_from_iter(bound))
        .map_err(map_sqlite_err)?;
    let mut rows = Vec::new();
    while let Some(row) = rows_iter.next().map_err(map_sqlite_err)? {
        let mut cells = Vec::with_capacity(col_count);
        for i in 0..col_count {
            let cell = row
                .get_ref(i)
                .map(from_sqlite_ref)
                .map_err(map_sqlite_err)?;
            cells.push(cell);
        }
        rows.push(cells);
    }

    Ok(QueryResult {
        columns,
        rows,
        affected_rows: None,
        execution_ms: start.elapsed().as_secs_f64() * 1000.0,
    })
}

fn exec_stream(
    conn: &Connection,
    sql: &str,
    params: &[SqlValue],
    tx: &mpsc::Sender<Result<QueryBatch>>,
) -> Result<()> {
    let mut stmt = conn.prepare(sql).map_err(map_sqlite_err)?;
    let col_count = stmt.column_count();
    let bound = to_sqlite_params(params);

    if col_count == 0 {
        let affected = stmt
            .execute(rusqlite::params_from_iter(bound))
            .map_err(map_sqlite_err)?;
        let _ = tx.blocking_send(Ok(QueryBatch {
            columns: Vec::new(),
            rows: Vec::new(),
            affected_rows: Some(affected as u64),
            done: true,
        }));
        return Ok(());
    }

    let columns: Vec<ColumnMeta> = (0..col_count)
        .map(|i| {
            let name = stmt.column_name(i).unwrap_or("").to_string();
            ColumnMeta::new(name, "ANY", true, false, (i + 1) as u32)
        })
        .collect();

    let mut rows_iter = stmt
        .query(rusqlite::params_from_iter(bound))
        .map_err(map_sqlite_err)?;
    let mut chunk = Vec::with_capacity(STREAM_CHUNK_ROWS);

    while let Some(row) = rows_iter.next().map_err(map_sqlite_err)? {
        let mut cells = Vec::with_capacity(col_count);
        for i in 0..col_count {
            cells.push(
                row.get_ref(i)
                    .map(from_sqlite_ref)
                    .map_err(map_sqlite_err)?,
            );
        }
        chunk.push(cells);
        if chunk.len() >= STREAM_CHUNK_ROWS {
            let batch = QueryBatch {
                columns: columns.clone(),
                rows: std::mem::take(&mut chunk),
                affected_rows: None,
                done: false,
            };
            if tx.blocking_send(Ok(batch)).is_err() {
                return Ok(());
            }
        }
    }

    let _ = tx.blocking_send(Ok(QueryBatch {
        columns,
        rows: chunk,
        affected_rows: None,
        done: true,
    }));
    Ok(())
}

fn map_sqlite_err(e: rusqlite::Error) -> AppError {
    if matches!(
        e,
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::OperationInterrupted,
                ..
            },
            _
        )
    ) {
        return AppError::new(ErrorCode::QueryCancelled, "Query cancelled").with_source(e);
    }
    AppError::new(ErrorCode::QuerySyntax, format!("SQLite error: {e}")).with_source(e)
}

#[derive(Debug, Default)]
struct SqliteTypeSystem;

impl TypeSystem for SqliteTypeSystem {
    fn dialect(&self) -> DialectId {
        DialectId::Sqlite
    }
}

#[derive(Debug, Default)]
struct SqliteIntrospector;

#[async_trait]
impl CatalogIntrospector for SqliteIntrospector {
    async fn list_schemas(&self, _session: &dyn SessionHandle) -> Result<Vec<SchemaInfo>> {
        Ok(vec![SchemaInfo {
            catalog_name: String::new(),
            schema_name: "main".to_string(),
        }])
    }

    async fn list_objects(
        &self,
        session: &dyn SessionHandle,
        schema: &str,
        _level: IntrospectionLevel,
    ) -> Result<Vec<ObjectSummary>> {
        let q_schema = quote_ident(DialectId::Sqlite, schema);
        let sql = format!(
            "SELECT name, type FROM {q_schema}.sqlite_master
             WHERE type IN ('table', 'view', 'trigger')
               AND name NOT LIKE 'sqlite_%'
             ORDER BY type, name"
        );
        let res = session.execute(&sql, &[]).await?;
        let mut out = Vec::with_capacity(res.rows.len());
        for row in res.rows {
            let name = row
                .first()
                .map(SqlValue::to_display_string)
                .unwrap_or_default();
            let raw_type = row
                .get(1)
                .map(SqlValue::to_display_string)
                .unwrap_or_default();
            let kind = match raw_type.as_str() {
                "view" => ObjectKind::View,
                "trigger" => ObjectKind::Trigger,
                _ => ObjectKind::Table,
            };
            out.push(ObjectSummary {
                catalog_name: String::new(),
                schema_name: schema.to_string(),
                name,
                kind,
                row_estimate: None,
                comment: None,
            });
        }
        Ok(out)
    }

    async fn introspect_object(
        &self,
        session: &dyn SessionHandle,
        schema: &str,
        name: &str,
        kind: ObjectKind,
        level: IntrospectionLevel,
    ) -> Result<TableDetailInfo> {
        let q_schema = quote_ident(DialectId::Sqlite, schema);
        let q_name = quote_ident(DialectId::Sqlite, name);

        let mut ddl_source = None;
        if matches!(level, IntrospectionLevel::Level3 | IntrospectionLevel::Auto) {
            let sql = format!("SELECT sql FROM {q_schema}.sqlite_master WHERE name = ?1 LIMIT 1");
            let res = session
                .execute(&sql, &[SqlValue::Text(name.to_string())])
                .await?;
            ddl_source = res
                .rows
                .first()
                .and_then(|r| r.first())
                .filter(|v| !v.is_null())
                .map(SqlValue::to_display_string);
        }

        let mut columns = Vec::new();
        let mut indexes = Vec::new();
        let mut foreign_keys = Vec::new();

        if matches!(kind, ObjectKind::Table | ObjectKind::View)
            && !matches!(level, IntrospectionLevel::Level1)
        {
            let col_res = session
                .execute(&format!("PRAGMA {q_schema}.table_xinfo({q_name})"), &[])
                .await?;
            for row in col_res.rows {
                let cid = row.first().and_then(as_i64).unwrap_or(0) as u32;
                let cname = row
                    .get(1)
                    .map(SqlValue::to_display_string)
                    .unwrap_or_default();
                let ctype = row
                    .get(2)
                    .map(SqlValue::to_display_string)
                    .unwrap_or_default();
                let notnull = row.get(3).and_then(as_i64).unwrap_or(0) != 0;
                let default_expr = row
                    .get(4)
                    .filter(|v| !v.is_null())
                    .map(SqlValue::to_display_string);
                let pk = row.get(5).and_then(as_i64).unwrap_or(0) > 0;
                let hidden = row.get(6).and_then(as_i64).unwrap_or(0);
                if hidden == 1 {
                    continue;
                }
                columns.push(CachedColumn {
                    ordinal: cid + 1,
                    name: cname,
                    data_type: if ctype.is_empty() {
                        "ANY".to_string()
                    } else {
                        ctype
                    },
                    nullable: !notnull && !pk,
                    primary_key: pk,
                    default_expr,
                    is_generated: hidden >= 2,
                    comment: None,
                });
            }

            if kind == ObjectKind::Table {
                let idx_res = session
                    .execute(&format!("PRAGMA {q_schema}.index_list({q_name})"), &[])
                    .await?;
                for row in idx_res.rows {
                    let iname = row
                        .get(1)
                        .map(SqlValue::to_display_string)
                        .unwrap_or_default();
                    let is_unique = row.get(2).and_then(as_i64).unwrap_or(0) != 0;
                    let origin = row
                        .get(3)
                        .map(SqlValue::to_display_string)
                        .unwrap_or_default();
                    let qi = quote_ident(DialectId::Sqlite, &iname);
                    let info_res = session
                        .execute(&format!("PRAGMA {q_schema}.index_info({qi})"), &[])
                        .await?;
                    let idx_cols: Vec<String> = info_res
                        .rows
                        .into_iter()
                        .filter_map(|r| {
                            r.get(2)
                                .filter(|v| !v.is_null())
                                .map(SqlValue::to_display_string)
                        })
                        .collect();
                    indexes.push(CachedIndex {
                        name: iname,
                        columns: idx_cols,
                        is_unique,
                        is_primary: origin == "pk",
                    });
                }

                let fk_res = session
                    .execute(
                        &format!("PRAGMA {q_schema}.foreign_key_list({q_name})"),
                        &[],
                    )
                    .await?;
                for row in fk_res.rows {
                    let id = row.first().and_then(as_i64).unwrap_or(0);
                    let to_table = row
                        .get(2)
                        .map(SqlValue::to_display_string)
                        .unwrap_or_default();
                    let from_col = row
                        .get(3)
                        .map(SqlValue::to_display_string)
                        .unwrap_or_default();
                    let to_col = row
                        .get(4)
                        .map(SqlValue::to_display_string)
                        .unwrap_or_default();
                    let on_update = row
                        .get(5)
                        .filter(|v| !v.is_null())
                        .map(SqlValue::to_display_string);
                    let on_delete = row
                        .get(6)
                        .filter(|v| !v.is_null())
                        .map(SqlValue::to_display_string);
                    foreign_keys.push(CachedForeignKey {
                        constraint_name: format!("fk_{name}_{id}_{from_col}"),
                        from_columns: vec![from_col],
                        to_schema: schema.to_string(),
                        to_table,
                        to_columns: vec![to_col],
                        on_update,
                        on_delete,
                        is_virtual: false,
                    });
                }
            }
        }

        Ok(TableDetailInfo {
            summary: ObjectSummary {
                catalog_name: String::new(),
                schema_name: schema.to_string(),
                name: name.to_string(),
                kind,
                row_estimate: None,
                comment: None,
            },
            columns,
            indexes,
            foreign_keys,
            ddl_source,
        })
    }
}

fn as_i64(v: &SqlValue) -> Option<i64> {
    match v {
        SqlValue::I64(n) => Some(*n),
        SqlValue::Text(s) => s.parse().ok(),
        _ => None,
    }
}

#[derive(Debug, Default)]
struct SqliteDdlGenerator;

impl DdlGenerator for SqliteDdlGenerator {
    fn dialect(&self) -> DialectId {
        DialectId::Sqlite
    }

    fn generate_create_table(&self, detail: &TableDetailInfo) -> String {
        if let Some(raw) = &detail.ddl_source
            && !raw.trim().is_empty()
        {
            return format!("{};", raw.trim().trim_end_matches(';'));
        }
        let mut lines = Vec::new();
        for c in &detail.columns {
            let mut line = format!(
                "    {} {}",
                quote_ident(DialectId::Sqlite, &c.name),
                c.data_type
            );
            if c.primary_key {
                line.push_str(" PRIMARY KEY");
            }
            if !c.nullable && !c.primary_key {
                line.push_str(" NOT NULL");
            }
            if let Some(def) = &c.default_expr {
                line.push_str(&format!(" DEFAULT {def}"));
            }
            lines.push(line);
        }
        format!(
            "CREATE TABLE {} (\n{}\n);",
            quote_ident(DialectId::Sqlite, &detail.summary.name),
            lines.join(",\n")
        )
    }
}

#[derive(Debug, Default)]
struct SqliteExplainProvider;

#[async_trait]
impl ExplainProvider for SqliteExplainProvider {
    async fn explain(
        &self,
        session: &dyn SessionHandle,
        sql: &str,
        _analyze: bool,
    ) -> Result<ExplainNode> {
        let res = session
            .execute(&format!("EXPLAIN QUERY PLAN {sql}"), &[])
            .await?;
        let rows: Vec<(i64, i64, String)> = res
            .rows
            .into_iter()
            .map(|r| {
                let id = r
                    .first()
                    .and_then(|v| match v {
                        SqlValue::I64(n) => Some(*n),
                        _ => v.to_display_string().parse().ok(),
                    })
                    .unwrap_or(0);
                let parent = r
                    .get(1)
                    .and_then(|v| match v {
                        SqlValue::I64(n) => Some(*n),
                        _ => v.to_display_string().parse().ok(),
                    })
                    .unwrap_or(0);
                let detail = r
                    .get(3)
                    .map(SqlValue::to_display_string)
                    .unwrap_or_default();
                (id, parent, detail)
            })
            .collect();
        let children = build_sqlite_plan_tree(&rows, 0);
        Ok(ExplainNode {
            operator: "QUERY PLAN".to_string(),
            relation: None,
            estimated_cost: Some(rows.len() as f64),
            estimated_rows: None,
            actual_time_ms: None,
            actual_rows: None,
            detail: format!("{} plan step(s)", rows.len()),
            children,
        })
    }
}

fn build_sqlite_plan_tree(rows: &[(i64, i64, String)], parent_id: i64) -> Vec<ExplainNode> {
    rows.iter()
        .filter(|(_, p, _)| *p == parent_id)
        .map(|(id, _, detail)| {
            let op = detail
                .split_whitespace()
                .next()
                .unwrap_or("STEP")
                .to_ascii_uppercase();
            let relation = if matches!(op.as_str(), "SCAN" | "SEARCH") {
                detail.split_whitespace().nth(1).map(str::to_string)
            } else {
                None
            };
            let is_scan = op == "SCAN" && !detail.contains("INDEX");
            ExplainNode {
                operator: op,
                relation,
                estimated_cost: Some(if is_scan { 10.0 } else { 2.0 }),
                estimated_rows: None,
                actual_time_ms: None,
                actual_rows: None,
                detail: detail.clone(),
                children: build_sqlite_plan_tree(rows, *id),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rudmes_core::DataSourceConfig;
    use rudmes_driver::run_driver_conformance;

    #[tokio::test]
    async fn sqlite_passes_shared_conformance_suite() {
        let driver = SqliteDriver::new();
        let mut cfg = DataSourceConfig::new("test", DialectId::Sqlite);
        cfg.file_path = Some(":memory:".into());
        let ctx = ConnectContext {
            config: cfg,
            password: None,
            ssh_secret: None,
            effective_host: String::new(),
            effective_port: 0,
            host_key_prompt: None,
        };
        let session = driver.connect(ctx).await.unwrap();
        run_driver_conformance(&driver, session.as_ref(), "main")
            .await
            .unwrap();

        seed_demo_database(session.as_ref()).await.unwrap();
        let plan = driver
            .explain_provider()
            .explain(
                session.as_ref(),
                "SELECT * FROM customers WHERE id = 1",
                false,
            )
            .await
            .unwrap();
        assert!(!plan.children.is_empty());
        session.close().await.unwrap();
    }
}
