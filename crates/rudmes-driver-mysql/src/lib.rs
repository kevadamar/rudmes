//! Native MySQL & MariaDB driver (`mysql_async` + `rustls`).
//!
//! Also supports TiDB and SingleStore (`P1-07`).

#![forbid(unsafe_code)]

use async_trait::async_trait;
use futures_util::TryStreamExt;
use mysql_async::prelude::Queryable;
use mysql_async::{
    Conn, OptsBuilder, Params, Pool, PoolConstraints, PoolOpts, Row, SslOpts, Value as MyVal,
};
use rudmes_core::{
    AppError, ColumnMeta, DialectId, ErrorCode, IntrospectionLevel, ObjectKind, Result, SqlValue,
    TlsMode, quote_ident,
};
use rudmes_driver::{
    CancelHandle, CatalogIntrospector, ConnectContext, DatabaseDriver, DdlGenerator,
    DiagnosticsReport, ExplainNode, ExplainProvider, ObjectSummary, QueryBatch, QueryResult,
    SchemaInfo, SessionHandle, TableDetailInfo, TypeSystem,
};
use rudmes_storage::{CachedColumn, CachedForeignKey, CachedIndex};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use tokio::sync::{Mutex, mpsc};

const STREAM_CHUNK_ROWS: usize = 500;

/// Native MySQL / MariaDB / TiDB / SingleStore driver.
#[derive(Debug, Default)]
pub struct MySqlDriver {
    types: MySqlTypeSystem,
    introspector: MySqlIntrospector,
    ddl: MySqlDdlGenerator,
    explain: MySqlExplainProvider,
}

impl MySqlDriver {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl DatabaseDriver for MySqlDriver {
    fn dialect(&self) -> DialectId {
        DialectId::MySql
    }

    fn supported_dialects(&self) -> Vec<DialectId> {
        vec![
            DialectId::MySql,
            DialectId::MariaDb,
            DialectId::TiDb,
            DialectId::SingleStore,
        ]
    }

    async fn connect(&self, ctx: ConnectContext) -> Result<Arc<dyn SessionHandle>> {
        let build_opts = |with_tls: bool, mode: TlsMode| {
            let mut opts = OptsBuilder::default()
                .ip_or_hostname(ctx.effective_host.clone())
                .tcp_port(if ctx.effective_port > 0 {
                    ctx.effective_port
                } else {
                    3306
                })
                .prefer_socket(false)
                .tcp_nodelay(true)
                .tcp_keepalive(Some(std::time::Duration::from_secs(30)));
            if let Some(constraints) = PoolConstraints::new(0, 2) {
                opts = opts.pool_opts(PoolOpts::default().with_constraints(constraints));
            }

            if let Some(user) = &ctx.config.username {
                opts = opts.user(Some(user.clone()));
            }
            if let Some(pw) = &ctx.password {
                opts = opts.pass(Some(pw.expose().to_string()));
            }
            if let Some(db) = &ctx.config.database {
                opts = opts.db_name(Some(db.clone()));
            }
            if with_tls {
                let mut ssl = SslOpts::default();
                if let Some(ca_path) = &ctx.config.tls_ca_cert_path {
                    ssl = ssl.with_root_certs(vec![PathBuf::from(ca_path).into()]);
                }
                if mode == TlsMode::VerifyCa {
                    ssl = ssl.with_danger_skip_domain_validation(true);
                }
                opts = opts.ssl_opts(ssl);
            }
            opts
        };

        let (pool, conn, tls_active) = match ctx.config.tls_mode {
            TlsMode::Disable => {
                let pool = Pool::new(build_opts(false, TlsMode::Disable));
                let conn = pool.get_conn().await.map_err(map_mysql_err)?;
                (pool, conn, false)
            }
            TlsMode::Prefer => {
                let tls_pool = Pool::new(build_opts(true, TlsMode::Prefer));
                match tls_pool.get_conn().await {
                    Ok(conn) => (tls_pool, conn, true),
                    Err(tls_err) => {
                        tracing::debug!(
                            error = %tls_err,
                            "MySQL TLS preferred negotiation failed; retrying without TLS"
                        );
                        let _ = tls_pool.disconnect().await;
                        let plain_pool = Pool::new(build_opts(false, TlsMode::Disable));
                        let conn = plain_pool.get_conn().await.map_err(map_mysql_err)?;
                        (plain_pool, conn, false)
                    }
                }
            }
            mode => {
                let pool = Pool::new(build_opts(true, mode));
                let conn = pool.get_conn().await.map_err(map_mysql_err)?;
                (pool, conn, true)
            }
        };

        let conn_id = conn.id();
        let alive = Arc::new(AtomicBool::new(true));

        Ok(Arc::new(MySqlSession {
            dialect: ctx.config.dialect,
            pool: pool.clone(),
            conn: Mutex::new(Some(conn)),
            cancel: Arc::new(MySqlCancelHandle { pool, conn_id }),
            alive,
            tls_active,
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

struct MySqlCancelHandle {
    pool: Pool,
    conn_id: u32,
}

#[async_trait]
impl CancelHandle for MySqlCancelHandle {
    async fn cancel(&self) -> Result<()> {
        let fut = async {
            let mut ctrl = self.pool.get_conn().await.map_err(map_mysql_err)?;
            ctrl.query_drop(format!("KILL QUERY {}", self.conn_id))
                .await
                .map_err(map_mysql_err)
        };
        tokio::time::timeout(std::time::Duration::from_secs(4), fut)
            .await
            .map_err(|_| {
                AppError::new(
                    ErrorCode::QueryCancelled,
                    "Timed out sending KILL QUERY to MySQL server",
                )
            })?
    }

    async fn force_kill(&self) -> Result<()> {
        let fut = async {
            let mut ctrl = self.pool.get_conn().await.map_err(map_mysql_err)?;
            ctrl.query_drop(format!("KILL CONNECTION {}", self.conn_id))
                .await
                .map_err(map_mysql_err)
        };
        tokio::time::timeout(std::time::Duration::from_secs(4), fut)
            .await
            .map_err(|_| {
                AppError::new(
                    ErrorCode::QueryCancelled,
                    "Timed out sending KILL CONNECTION to MySQL server",
                )
            })?
    }
}

struct MySqlInFlightGuard {
    alive: Arc<AtomicBool>,
    completed: bool,
}

impl Drop for MySqlInFlightGuard {
    fn drop(&mut self) {
        if !self.completed {
            // Async query future was aborted/dropped mid-flight (e.g. Stop / Timeout);
            // unread packets may remain on the TCP stream, so force a clean reconnect.
            self.alive.store(false, Ordering::SeqCst);
        }
    }
}

/// Returns `true` when `err` indicates that the underlying MySQL transport/session
/// can no longer be reused safely (EOF, TCP reset, `wait_timeout` close, server shutdown,
/// or out-of-order wire state). Normal SQL syntax/runtime errors return `false`.
fn is_fatal_mysql_err(err: &mysql_async::Error) -> bool {
    match err {
        mysql_async::Error::Io(_) | mysql_async::Error::Other(_) | mysql_async::Error::Url(_) => {
            true
        }
        mysql_async::Error::Driver(d) => !matches!(
            d,
            mysql_async::DriverError::FromValue { .. }
                | mysql_async::DriverError::FromRow { .. }
                | mysql_async::DriverError::Params(_)
                | mysql_async::DriverError::MixedParams
                | mysql_async::DriverError::NestedTransaction
        ),
        // 1053 = ER_SERVER_SHUTDOWN, 2006 = CR_SERVER_GONE_ERROR,
        // 2013 = CR_SERVER_LOST, 4031 = ER_CLIENT_INTERACTION_TIMEOUT
        mysql_async::Error::Server(s) => matches!(s.code, 1053 | 2006 | 2013 | 4031),
    }
}

struct MySqlSession {
    dialect: DialectId,
    pool: Pool,
    conn: Mutex<Option<Conn>>,
    cancel: Arc<MySqlCancelHandle>,
    alive: Arc<AtomicBool>,
    tls_active: bool,
}

#[async_trait]
impl SessionHandle for MySqlSession {
    fn dialect(&self) -> DialectId {
        self.dialect
    }

    async fn ping(&self) -> Result<DiagnosticsReport> {
        let start = Instant::now();
        let res = self.execute("SELECT VERSION(), DATABASE()", &[]).await?;
        let latency_ms = start.elapsed().as_secs_f64() * 1000.0;
        let server_version = res
            .rows
            .first()
            .and_then(|r| r.first())
            .map_or_else(|| "MySQL".to_string(), SqlValue::to_display_string);
        let current_database = res
            .rows
            .first()
            .and_then(|r| r.get(1))
            .filter(|v| !v.is_null())
            .map(SqlValue::to_display_string);
        Ok(DiagnosticsReport {
            server_version,
            latency_ms,
            tls_active: self.tls_active,
            current_database,
        })
    }

    async fn execute(&self, sql: &str, params: &[SqlValue]) -> Result<QueryResult> {
        let start = Instant::now();
        let mut guard = self.conn.lock().await;
        if guard.as_ref().is_some_and(Conn::is_disconnected) {
            *guard = None;
            self.alive.store(false, Ordering::SeqCst);
        }
        let Some(conn) = guard.as_mut() else {
            self.alive.store(false, Ordering::SeqCst);
            return Err(AppError::new(
                ErrorCode::Connection,
                "MySQL connection closed by server",
            ));
        };

        let mut in_flight = MySqlInFlightGuard {
            alive: self.alive.clone(),
            completed: false,
        };

        // Use the text protocol when no parameters are bound so MySQL accepts
        // DDL, transaction commands, and `SHOW CREATE ...` (avoiding ERROR 1295).
        let raw_res = if params.is_empty() {
            match conn.query_iter(sql).await {
                Ok(result) => collect_mysql_result_raw(result, start).await,
                Err(e) => Err(e),
            }
        } else {
            let my_params = to_mysql_params(params);
            match conn.exec_iter(sql, my_params).await {
                Ok(result) => collect_mysql_result_raw(result, start).await,
                Err(e) => Err(e),
            }
        };

        in_flight.completed = true;
        match raw_res {
            Ok(qr) => {
                if conn.is_disconnected() {
                    *guard = None;
                    self.alive.store(false, Ordering::SeqCst);
                }
                Ok(qr)
            }
            Err(e) => {
                if conn.is_disconnected() || is_fatal_mysql_err(&e) {
                    *guard = None;
                    self.alive.store(false, Ordering::SeqCst);
                }
                Err(map_mysql_err(e))
            }
        }
    }

    async fn execute_stream(
        &self,
        sql: &str,
        params: &[SqlValue],
        tx: mpsc::Sender<Result<QueryBatch>>,
    ) -> Result<()> {
        let mut guard = self.conn.lock().await;
        if guard.as_ref().is_some_and(Conn::is_disconnected) {
            *guard = None;
            self.alive.store(false, Ordering::SeqCst);
        }
        let Some(conn) = guard.as_mut() else {
            self.alive.store(false, Ordering::SeqCst);
            return Err(AppError::new(
                ErrorCode::Connection,
                "MySQL connection closed by server",
            ));
        };

        let mut in_flight = MySqlInFlightGuard {
            alive: self.alive.clone(),
            completed: false,
        };

        let raw_res = if params.is_empty() {
            match conn.query_iter(sql).await {
                Ok(result) => stream_mysql_result_raw(result, tx).await,
                Err(e) => Err(e),
            }
        } else {
            let my_params = to_mysql_params(params);
            match conn.exec_iter(sql, my_params).await {
                Ok(result) => stream_mysql_result_raw(result, tx).await,
                Err(e) => Err(e),
            }
        };

        in_flight.completed = true;
        match raw_res {
            Ok(()) => {
                if conn.is_disconnected() {
                    *guard = None;
                    self.alive.store(false, Ordering::SeqCst);
                }
                Ok(())
            }
            Err(e) => {
                if conn.is_disconnected() || is_fatal_mysql_err(&e) {
                    *guard = None;
                    self.alive.store(false, Ordering::SeqCst);
                }
                Err(map_mysql_err(e))
            }
        }
    }

    async fn begin_transaction(&self) -> Result<()> {
        let _ = self.execute("START TRANSACTION", &[]).await?;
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
        let sql = if read_only {
            "SET SESSION TRANSACTION READ ONLY"
        } else {
            "SET SESSION TRANSACTION READ WRITE"
        };
        let _ = self.execute(sql, &[]).await?;
        Ok(())
    }

    fn cancel_handle(&self) -> Arc<dyn CancelHandle> {
        self.cancel.clone()
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    async fn close(&self) -> Result<()> {
        if let Some(conn) = self.conn.lock().await.take() {
            let _ = conn.disconnect().await;
        }
        let _ = self.pool.clone().disconnect().await;
        self.alive.store(false, Ordering::SeqCst);
        Ok(())
    }
}

fn extract_mysql_columns<P: mysql_async::prelude::Protocol>(
    result: &mysql_async::QueryResult<'_, '_, P>,
) -> Vec<ColumnMeta> {
    result
        .columns_ref()
        .iter()
        .enumerate()
        .map(|(i, c)| {
            ColumnMeta::new(
                c.name_str().to_string(),
                format!("{:?}", c.column_type()),
                true,
                false,
                (i + 1) as u32,
            )
        })
        .collect()
}

async fn collect_mysql_result_raw<P: mysql_async::prelude::Protocol>(
    mut result: mysql_async::QueryResult<'_, '_, P>,
    start: Instant,
) -> std::result::Result<QueryResult, mysql_async::Error> {
    let columns = extract_mysql_columns(&result);
    let affected = result.affected_rows();
    let rows: Vec<Row> = result.collect().await?;
    let decoded: Vec<Vec<SqlValue>> = rows.into_iter().map(decode_mysql_row).collect();
    let no_cols = columns.is_empty();
    Ok(QueryResult {
        columns,
        rows: decoded,
        affected_rows: if no_cols { Some(affected) } else { None },
        execution_ms: start.elapsed().as_secs_f64() * 1000.0,
    })
}

async fn stream_mysql_result_raw<P: mysql_async::prelude::Protocol + Unpin>(
    mut result: mysql_async::QueryResult<'_, '_, P>,
    tx: mpsc::Sender<Result<QueryBatch>>,
) -> std::result::Result<(), mysql_async::Error> {
    let columns = extract_mysql_columns(&result);
    if columns.is_empty() {
        let affected = result.affected_rows();
        let _ = result.drop_result().await;
        let _ = tx
            .send(Ok(QueryBatch {
                columns: Vec::new(),
                rows: Vec::new(),
                affected_rows: Some(affected),
                done: true,
            }))
            .await;
        return Ok(());
    }
    let mut cancelled = false;
    if let Some(stream) = result.stream::<Row>().await? {
        futures_util::pin_mut!(stream);
        let mut chunk = Vec::with_capacity(STREAM_CHUNK_ROWS);
        while let Some(row) = stream.try_next().await? {
            chunk.push(decode_mysql_row(row));
            if chunk.len() >= STREAM_CHUNK_ROWS {
                let batch = QueryBatch {
                    columns: columns.clone(),
                    rows: std::mem::take(&mut chunk),
                    affected_rows: None,
                    done: false,
                };
                if tx.send(Ok(batch)).await.is_err() {
                    cancelled = true;
                    break;
                }
            }
        }
        if !cancelled {
            let _ = tx
                .send(Ok(QueryBatch {
                    columns,
                    rows: chunk,
                    affected_rows: None,
                    done: true,
                }))
                .await;
        }
    } else {
        let _ = tx
            .send(Ok(QueryBatch {
                columns,
                rows: Vec::new(),
                affected_rows: None,
                done: true,
            }))
            .await;
    }
    if cancelled {
        let _ = result.drop_result().await;
    }
    Ok(())
}

fn to_mysql_params(params: &[SqlValue]) -> Params {
    if params.is_empty() {
        return Params::Empty;
    }
    let vals: Vec<MyVal> = params
        .iter()
        .map(|v| match v {
            SqlValue::Null => MyVal::NULL,
            SqlValue::Bool(b) => MyVal::Int(i64::from(*b)),
            SqlValue::I64(n) => MyVal::Int(*n),
            SqlValue::F64(x) => MyVal::Double(*x),
            SqlValue::Bytes(b) => MyVal::Bytes(b.clone()),
            other => MyVal::Bytes(other.to_display_string().into_bytes()),
        })
        .collect();
    Params::Positional(vals)
}

fn decode_mysql_row(row: Row) -> Vec<SqlValue> {
    row.unwrap()
        .into_iter()
        .map(|val| match val {
            MyVal::NULL => SqlValue::Null,
            MyVal::Bytes(b) => match String::from_utf8(b) {
                Ok(s) => SqlValue::Text(s),
                Err(e) => SqlValue::Bytes(e.into_bytes()),
            },
            MyVal::Int(n) => SqlValue::I64(n),
            MyVal::UInt(u) => {
                i64::try_from(u).map_or_else(|_| SqlValue::Decimal(u.to_string()), SqlValue::I64)
            }
            MyVal::Float(f) => SqlValue::F64(f64::from(f)),
            MyVal::Double(d) => SqlValue::F64(d),
            MyVal::Date(y, m, d, h, min, s, us) => {
                if h == 0 && min == 0 && s == 0 && us == 0 {
                    SqlValue::Date(format!("{y:04}-{m:02}-{d:02}"))
                } else {
                    SqlValue::Timestamp(format!("{y:04}-{m:02}-{d:02} {h:02}:{min:02}:{s:02}"))
                }
            }
            MyVal::Time(neg, d, h, m, s, _us) => {
                let sign = if neg { "-" } else { "" };
                let total_h = u64::from(d) * 24 + u64::from(h);
                SqlValue::Time(format!("{sign}{total_h:02}:{m:02}:{s:02}"))
            }
        })
        .collect()
}

fn map_mysql_err(e: mysql_async::Error) -> AppError {
    AppError::new(ErrorCode::Connection, format!("MySQL error: {e}")).with_source(e)
}

#[derive(Debug, Default)]
struct MySqlTypeSystem;

impl TypeSystem for MySqlTypeSystem {
    fn dialect(&self) -> DialectId {
        DialectId::MySql
    }
}

#[derive(Debug, Default)]
struct MySqlIntrospector;

#[async_trait]
impl CatalogIntrospector for MySqlIntrospector {
    async fn list_schemas(&self, session: &dyn SessionHandle) -> Result<Vec<SchemaInfo>> {
        let res = session
            .execute(
                "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA
                 WHERE SCHEMA_NAME NOT IN ('information_schema', 'mysql', 'performance_schema', 'sys')
                 ORDER BY SCHEMA_NAME",
                &[],
            )
            .await?;
        Ok(res
            .rows
            .into_iter()
            .filter_map(|r| {
                r.first().map(|v| SchemaInfo {
                    catalog_name: String::new(),
                    schema_name: v.to_display_string(),
                })
            })
            .collect())
    }

    async fn list_objects(
        &self,
        session: &dyn SessionHandle,
        schema: &str,
        _level: IntrospectionLevel,
    ) -> Result<Vec<ObjectSummary>> {
        // Omit `TABLE_ROWS` and `TABLE_COMMENT` to stay on MySQL's lightweight
        // metadata path without opening `.ibd` tablespaces or computing live InnoDB stats.
        let res = session
            .execute(
                "SELECT TABLE_NAME, TABLE_TYPE
                 FROM information_schema.TABLES
                 WHERE TABLE_SCHEMA = ?
                 ORDER BY TABLE_TYPE, TABLE_NAME",
                &[SqlValue::Text(schema.to_string())],
            )
            .await?;
        Ok(res
            .rows
            .into_iter()
            .map(|r| {
                let kind = match r.get(1).map(SqlValue::to_display_string).as_deref() {
                    Some("VIEW") => ObjectKind::View,
                    _ => ObjectKind::Table,
                };
                ObjectSummary {
                    catalog_name: String::new(),
                    schema_name: schema.to_string(),
                    name: r
                        .first()
                        .map(SqlValue::to_display_string)
                        .unwrap_or_default(),
                    kind,
                    row_estimate: None,
                    comment: None,
                }
            })
            .collect())
    }

    async fn introspect_object(
        &self,
        session: &dyn SessionHandle,
        schema: &str,
        name: &str,
        kind: ObjectKind,
        level: IntrospectionLevel,
    ) -> Result<TableDetailInfo> {
        let mut columns = Vec::new();
        let mut indexes = Vec::new();
        let mut foreign_keys = Vec::new();
        let mut ddl_source = None;

        if matches!(kind, ObjectKind::Table | ObjectKind::View)
            && !matches!(level, IntrospectionLevel::Level1)
        {
            let col_res = session
                .execute(
                    "SELECT ORDINAL_POSITION, COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE,
                            COLUMN_KEY, COLUMN_DEFAULT, EXTRA, COLUMN_COMMENT
                     FROM information_schema.COLUMNS
                     WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?
                     ORDER BY ORDINAL_POSITION",
                    &[SqlValue::Text(schema.into()), SqlValue::Text(name.into())],
                )
                .await?;
            for r in col_res.rows {
                let extra = r
                    .get(6)
                    .map(SqlValue::to_display_string)
                    .unwrap_or_default();
                columns.push(CachedColumn {
                    ordinal: r
                        .first()
                        .and_then(|v| match v {
                            SqlValue::I64(n) => Some(*n as u32),
                            _ => None,
                        })
                        .unwrap_or(0),
                    name: r
                        .get(1)
                        .map(SqlValue::to_display_string)
                        .unwrap_or_default(),
                    data_type: r
                        .get(2)
                        .map(SqlValue::to_display_string)
                        .unwrap_or_default(),
                    nullable: r.get(3).map(SqlValue::to_display_string).as_deref() == Some("YES"),
                    primary_key: r.get(4).map(SqlValue::to_display_string).as_deref()
                        == Some("PRI"),
                    default_expr: r
                        .get(5)
                        .filter(|v| !v.is_null())
                        .map(SqlValue::to_display_string),
                    is_generated: extra.to_ascii_uppercase().contains("GENERATED"),
                    comment: r
                        .get(7)
                        .filter(|v| !v.is_null())
                        .map(SqlValue::to_display_string)
                        .filter(|s| !s.is_empty()),
                });
            }

            if kind == ObjectKind::Table {
                let idx_res = session
                    .execute(
                        "SELECT INDEX_NAME, GROUP_CONCAT(COLUMN_NAME ORDER BY SEQ_IN_INDEX SEPARATOR ','),
                                MIN(NON_UNIQUE)
                         FROM information_schema.STATISTICS
                         WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?
                         GROUP BY INDEX_NAME
                         ORDER BY INDEX_NAME",
                        &[SqlValue::Text(schema.into()), SqlValue::Text(name.into())],
                    )
                    .await?;
                for r in idx_res.rows {
                    let iname = r
                        .first()
                        .map(SqlValue::to_display_string)
                        .unwrap_or_default();
                    let cols = r
                        .get(1)
                        .map(SqlValue::to_display_string)
                        .map(|s| s.split(',').map(str::to_string).collect())
                        .unwrap_or_default();
                    let non_unique = r.get(2).and_then(|v| match v {
                        SqlValue::I64(n) => Some(*n),
                        _ => None,
                    });
                    indexes.push(CachedIndex {
                        is_primary: iname == "PRIMARY",
                        is_unique: non_unique == Some(0),
                        name: iname,
                        columns: cols,
                    });
                }

                let fk_res = session
                    .execute(
                        "SELECT CONSTRAINT_NAME, COLUMN_NAME, REFERENCED_TABLE_SCHEMA,
                                REFERENCED_TABLE_NAME, REFERENCED_COLUMN_NAME
                         FROM information_schema.KEY_COLUMN_USAGE
                         WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?
                           AND REFERENCED_TABLE_NAME IS NOT NULL
                         ORDER BY CONSTRAINT_NAME, ORDINAL_POSITION",
                        &[SqlValue::Text(schema.into()), SqlValue::Text(name.into())],
                    )
                    .await?;
                for r in fk_res.rows {
                    foreign_keys.push(CachedForeignKey {
                        constraint_name: r
                            .first()
                            .map(SqlValue::to_display_string)
                            .unwrap_or_default(),
                        from_columns: vec![
                            r.get(1)
                                .map(SqlValue::to_display_string)
                                .unwrap_or_default(),
                        ],
                        to_schema: r
                            .get(2)
                            .map(SqlValue::to_display_string)
                            .unwrap_or_default(),
                        to_table: r
                            .get(3)
                            .map(SqlValue::to_display_string)
                            .unwrap_or_default(),
                        to_columns: vec![
                            r.get(4)
                                .map(SqlValue::to_display_string)
                                .unwrap_or_default(),
                        ],
                        on_update: None,
                        on_delete: None,
                        is_virtual: false,
                    });
                }
            }

            if matches!(level, IntrospectionLevel::Level3) {
                let qs = quote_ident(DialectId::MySql, schema);
                let qt = quote_ident(DialectId::MySql, name);
                let stmt = if kind == ObjectKind::View {
                    format!("SHOW CREATE VIEW {qs}.{qt}")
                } else {
                    format!("SHOW CREATE TABLE {qs}.{qt}")
                };
                if let Ok(res) = session.execute(&stmt, &[]).await {
                    ddl_source = res
                        .rows
                        .first()
                        .and_then(|r| r.get(1))
                        .map(SqlValue::to_display_string);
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

    async fn list_all_objects_l1(
        &self,
        session: &dyn SessionHandle,
    ) -> Result<Option<Vec<ObjectSummary>>> {
        // Select ONLY `TABLE_SCHEMA, TABLE_NAME, TABLE_TYPE` (no `TABLE_ROWS` / `TABLE_COMMENT`)
        // so MySQL avoids opening `.ibd` files or performing InnoDB stats page dives on large servers.
        let res = session
            .execute(
                "SELECT TABLE_SCHEMA, TABLE_NAME, TABLE_TYPE
                 FROM information_schema.TABLES
                 WHERE TABLE_SCHEMA NOT IN ('information_schema', 'mysql', 'performance_schema', 'sys')
                 ORDER BY TABLE_SCHEMA, TABLE_TYPE, TABLE_NAME",
                &[],
            )
            .await?;
        let out = res
            .rows
            .into_iter()
            .map(|r| {
                let schema_name = r
                    .first()
                    .map(SqlValue::to_display_string)
                    .unwrap_or_default();
                let name = r
                    .get(1)
                    .map(SqlValue::to_display_string)
                    .unwrap_or_default();
                let kind = match r.get(2).map(SqlValue::to_display_string).as_deref() {
                    Some("VIEW") => ObjectKind::View,
                    _ => ObjectKind::Table,
                };
                ObjectSummary {
                    catalog_name: String::new(),
                    schema_name,
                    name,
                    kind,
                    row_estimate: None,
                    comment: None,
                }
            })
            .collect();
        Ok(Some(out))
    }

    async fn introspect_schema_bulk(
        &self,
        session: &dyn SessionHandle,
        schema: &str,
        objects: &[ObjectSummary],
        level: IntrospectionLevel,
    ) -> Result<Option<Vec<TableDetailInfo>>> {
        if objects.is_empty() || matches!(level, IntrospectionLevel::Level1) {
            return Ok(Some(
                objects
                    .iter()
                    .cloned()
                    .map(|summary| TableDetailInfo {
                        summary,
                        columns: Vec::new(),
                        indexes: Vec::new(),
                        foreign_keys: Vec::new(),
                        ddl_source: None,
                    })
                    .collect(),
            ));
        }

        use std::collections::{BTreeMap, HashMap};

        let mut cols_by_table: HashMap<String, Vec<CachedColumn>> = HashMap::new();
        let col_res = session
            .execute(
                "SELECT TABLE_NAME, ORDINAL_POSITION, COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE,
                        COLUMN_KEY, COLUMN_DEFAULT, EXTRA, COLUMN_COMMENT
                 FROM information_schema.COLUMNS
                 WHERE TABLE_SCHEMA = ?
                 ORDER BY TABLE_NAME, ORDINAL_POSITION",
                &[SqlValue::Text(schema.to_string())],
            )
            .await?;
        for r in col_res.rows {
            let tbl = r
                .first()
                .map(SqlValue::to_display_string)
                .unwrap_or_default();
            let extra = r
                .get(7)
                .map(SqlValue::to_display_string)
                .unwrap_or_default();
            cols_by_table.entry(tbl).or_default().push(CachedColumn {
                ordinal: r
                    .get(1)
                    .and_then(|v| match v {
                        SqlValue::I64(n) => Some(*n as u32),
                        _ => None,
                    })
                    .unwrap_or(0),
                name: r
                    .get(2)
                    .map(SqlValue::to_display_string)
                    .unwrap_or_default(),
                data_type: r
                    .get(3)
                    .map(SqlValue::to_display_string)
                    .unwrap_or_default(),
                nullable: r.get(4).map(SqlValue::to_display_string).as_deref() == Some("YES"),
                primary_key: r.get(5).map(SqlValue::to_display_string).as_deref() == Some("PRI"),
                default_expr: r
                    .get(6)
                    .filter(|v| !v.is_null())
                    .map(SqlValue::to_display_string),
                is_generated: extra.to_ascii_uppercase().contains("GENERATED"),
                comment: r
                    .get(8)
                    .filter(|v| !v.is_null())
                    .map(SqlValue::to_display_string)
                    .filter(|s| !s.is_empty()),
            });
        }

        // Group index columns in Rust to avoid MySQL `GROUP_CONCAT` length caps and temp-table sorts.
        let mut idx_groups: HashMap<String, BTreeMap<String, (bool, Vec<String>)>> = HashMap::new();
        let idx_res = session
            .execute(
                "SELECT TABLE_NAME, INDEX_NAME, COLUMN_NAME, NON_UNIQUE
                 FROM information_schema.STATISTICS
                 WHERE TABLE_SCHEMA = ?
                 ORDER BY TABLE_NAME, INDEX_NAME, SEQ_IN_INDEX",
                &[SqlValue::Text(schema.to_string())],
            )
            .await?;
        for r in idx_res.rows {
            let tbl = r
                .first()
                .map(SqlValue::to_display_string)
                .unwrap_or_default();
            let iname = r
                .get(1)
                .map(SqlValue::to_display_string)
                .unwrap_or_default();
            let col = r
                .get(2)
                .map(SqlValue::to_display_string)
                .unwrap_or_default();
            let is_unique = r
                .get(3)
                .and_then(|v| match v {
                    SqlValue::I64(n) => Some(*n == 0),
                    _ => None,
                })
                .unwrap_or(false);
            let entry = idx_groups
                .entry(tbl)
                .or_default()
                .entry(iname)
                .or_insert_with(|| (is_unique, Vec::new()));
            if !col.is_empty() {
                entry.1.push(col);
            }
        }

        // Group composite foreign keys cleanly per (table, constraint_name).
        let mut fk_groups: HashMap<String, BTreeMap<String, CachedForeignKey>> = HashMap::new();
        let fk_res = session
            .execute(
                "SELECT TABLE_NAME, CONSTRAINT_NAME, COLUMN_NAME, REFERENCED_TABLE_SCHEMA,
                        REFERENCED_TABLE_NAME, REFERENCED_COLUMN_NAME
                 FROM information_schema.KEY_COLUMN_USAGE
                 WHERE TABLE_SCHEMA = ?
                   AND REFERENCED_TABLE_NAME IS NOT NULL
                 ORDER BY TABLE_NAME, CONSTRAINT_NAME, ORDINAL_POSITION",
                &[SqlValue::Text(schema.to_string())],
            )
            .await?;
        for r in fk_res.rows {
            let tbl = r
                .first()
                .map(SqlValue::to_display_string)
                .unwrap_or_default();
            let cname = r
                .get(1)
                .map(SqlValue::to_display_string)
                .unwrap_or_default();
            let from_col = r
                .get(2)
                .map(SqlValue::to_display_string)
                .unwrap_or_default();
            let to_schema = r
                .get(3)
                .map(SqlValue::to_display_string)
                .unwrap_or_default();
            let to_table = r
                .get(4)
                .map(SqlValue::to_display_string)
                .unwrap_or_default();
            let to_col = r
                .get(5)
                .map(SqlValue::to_display_string)
                .unwrap_or_default();
            let fk = fk_groups
                .entry(tbl)
                .or_default()
                .entry(cname.clone())
                .or_insert_with(|| CachedForeignKey {
                    constraint_name: cname,
                    from_columns: Vec::new(),
                    to_schema,
                    to_table,
                    to_columns: Vec::new(),
                    on_update: None,
                    on_delete: None,
                    is_virtual: false,
                });
            if !from_col.is_empty() {
                fk.from_columns.push(from_col);
            }
            if !to_col.is_empty() {
                fk.to_columns.push(to_col);
            }
        }

        let mut out = Vec::with_capacity(objects.len());
        for obj in objects {
            let columns = cols_by_table.remove(&obj.name).unwrap_or_default();
            let indexes = idx_groups
                .remove(&obj.name)
                .map(|m| {
                    m.into_iter()
                        .map(|(iname, (is_unique, columns))| CachedIndex {
                            is_primary: iname == "PRIMARY",
                            is_unique,
                            name: iname,
                            columns,
                        })
                        .collect()
                })
                .unwrap_or_default();
            let foreign_keys = fk_groups
                .remove(&obj.name)
                .map(|m| m.into_values().collect())
                .unwrap_or_default();

            let mut ddl_source = None;
            if matches!(level, IntrospectionLevel::Level3)
                && matches!(obj.kind, ObjectKind::Table | ObjectKind::View)
            {
                let qs = quote_ident(DialectId::MySql, schema);
                let qt = quote_ident(DialectId::MySql, &obj.name);
                let stmt = if obj.kind == ObjectKind::View {
                    format!("SHOW CREATE VIEW {qs}.{qt}")
                } else {
                    format!("SHOW CREATE TABLE {qs}.{qt}")
                };
                if let Ok(res) = session.execute(&stmt, &[]).await {
                    ddl_source = res
                        .rows
                        .first()
                        .and_then(|r| r.get(1))
                        .map(SqlValue::to_display_string);
                }
            }

            out.push(TableDetailInfo {
                summary: obj.clone(),
                columns,
                indexes,
                foreign_keys,
                ddl_source,
            });
        }
        Ok(Some(out))
    }
}

#[derive(Debug, Default)]
struct MySqlDdlGenerator;

impl DdlGenerator for MySqlDdlGenerator {
    fn dialect(&self) -> DialectId {
        DialectId::MySql
    }

    fn generate_create_table(&self, detail: &TableDetailInfo) -> String {
        if let Some(raw) = &detail.ddl_source
            && !raw.trim().is_empty()
        {
            return format!("{};", raw.trim().trim_end_matches(';'));
        }
        let qs = quote_ident(DialectId::MySql, &detail.summary.schema_name);
        let qt = quote_ident(DialectId::MySql, &detail.summary.name);
        let mut lines = Vec::new();
        for c in &detail.columns {
            let mut line = format!(
                "    {} {}",
                quote_ident(DialectId::MySql, &c.name),
                c.data_type
            );
            if !c.nullable {
                line.push_str(" NOT NULL");
            }
            if let Some(def) = &c.default_expr {
                line.push_str(&format!(" DEFAULT {def}"));
            }
            lines.push(line);
        }
        let pk_cols: Vec<String> = detail
            .columns
            .iter()
            .filter(|c| c.primary_key)
            .map(|c| quote_ident(DialectId::MySql, &c.name))
            .collect();
        if !pk_cols.is_empty() {
            lines.push(format!("    PRIMARY KEY ({})", pk_cols.join(", ")));
        }
        format!("CREATE TABLE {qs}.{qt} (\n{}\n);", lines.join(",\n"))
    }
}

#[derive(Debug, Default)]
struct MySqlExplainProvider;

#[async_trait]
impl ExplainProvider for MySqlExplainProvider {
    async fn explain(
        &self,
        session: &dyn SessionHandle,
        sql: &str,
        analyze: bool,
    ) -> Result<ExplainNode> {
        let stmt = if analyze {
            format!("EXPLAIN ANALYZE {sql}")
        } else {
            format!("EXPLAIN FORMAT=JSON {sql}")
        };
        let res = session.execute(&stmt, &[]).await?;
        let raw = res
            .rows
            .first()
            .and_then(|r| r.first())
            .map(SqlValue::to_display_string)
            .unwrap_or_default();
        if !analyze
            && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw)
            && let Some(qb) = parsed.get("query_block")
        {
            return Ok(parse_mysql_query_block(qb));
        }
        Ok(ExplainNode {
            operator: if analyze { "ANALYZE" } else { "QUERY BLOCK" }.to_string(),
            relation: None,
            estimated_cost: None,
            estimated_rows: None,
            actual_time_ms: None,
            actual_rows: None,
            detail: raw,
            children: Vec::new(),
        })
    }
}

fn parse_mysql_query_block(qb: &serde_json::Value) -> ExplainNode {
    let cost = qb
        .get("cost_info")
        .and_then(|c| c.get("query_cost"))
        .and_then(parse_json_num);
    let mut children = Vec::new();
    if let Some(table) = qb.get("table") {
        children.push(parse_mysql_table_node(table));
    }
    if let Some(nl) = qb.get("nested_loop").and_then(serde_json::Value::as_array) {
        for item in nl {
            if let Some(tbl) = item.get("table") {
                children.push(parse_mysql_table_node(tbl));
            }
        }
    }
    ExplainNode {
        operator: "QUERY BLOCK".to_string(),
        relation: None,
        estimated_cost: cost,
        estimated_rows: None,
        actual_time_ms: None,
        actual_rows: None,
        detail: qb
            .get("select_id")
            .map(|id| format!("select_id={id}"))
            .unwrap_or_default(),
        children,
    }
}

fn parse_mysql_table_node(tbl: &serde_json::Value) -> ExplainNode {
    let access = tbl
        .get("access_type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("SCAN");
    let relation = tbl
        .get("table_name")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    let rows = tbl
        .get("rows_examined_per_scan")
        .or_else(|| tbl.get("rows_produced_per_join"))
        .and_then(parse_json_num);
    let cost = tbl
        .get("cost_info")
        .and_then(|c| c.get("read_cost").or_else(|| c.get("eval_cost")))
        .and_then(parse_json_num);
    let key = tbl
        .get("key")
        .and_then(serde_json::Value::as_str)
        .map(|k| format!("key={k}"))
        .unwrap_or_default();
    ExplainNode {
        operator: access.to_ascii_uppercase(),
        relation,
        estimated_cost: cost,
        estimated_rows: rows,
        actual_time_ms: None,
        actual_rows: None,
        detail: key,
        children: Vec::new(),
    }
}

fn parse_json_num(v: &serde_json::Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fatal_mysql_error_classification() {
        assert!(is_fatal_mysql_err(&mysql_async::Error::Driver(
            mysql_async::DriverError::ConnectionClosed
        )));
        assert!(is_fatal_mysql_err(&mysql_async::Error::Driver(
            mysql_async::DriverError::PacketOutOfOrder
        )));
        assert!(is_fatal_mysql_err(&mysql_async::Error::Io(
            mysql_async::IoError::Io(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "broken pipe",
            ))
        )));
        assert!(is_fatal_mysql_err(&mysql_async::Error::Server(
            mysql_async::ServerError {
                code: 4031,
                message: "The client was disconnected by the server because of inactivity".into(),
                state: "HY000".into(),
            }
        )));
        assert!(is_fatal_mysql_err(&mysql_async::Error::Server(
            mysql_async::ServerError {
                code: 2006,
                message: "MySQL server has gone away".into(),
                state: "HY000".into(),
            }
        )));
        // Normal SQL syntax / table errors must NOT mark the TCP connection dead.
        assert!(!is_fatal_mysql_err(&mysql_async::Error::Server(
            mysql_async::ServerError {
                code: 1064,
                message: "You have an error in your SQL syntax".into(),
                state: "42000".into(),
            }
        )));
        assert!(!is_fatal_mysql_err(&mysql_async::Error::Driver(
            mysql_async::DriverError::MixedParams
        )));
    }
}
