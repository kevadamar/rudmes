//! Native PostgreSQL driver (`tokio-postgres` + `tokio-postgres-rustls`).
//!
//! Also covers wire-compatible dialects: CockroachDB, Redshift, Greenplum,
//! and YugabyteDB (`P1-06`).

#![forbid(unsafe_code)]

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use futures_util::TryStreamExt;
use rudmes_core::{
    AppError, ColumnMeta, DialectId, ErrorCode, IntrospectionLevel, ObjectKind, Result, SqlValue,
    TlsMode, quote_ident,
};
use rudmes_crypto::{TlsClientParams, build_tls_client_config};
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
use tokio_postgres::types::{ToSql, Type};
use tokio_postgres::{CancelToken, Client, NoTls, Row};
use tokio_postgres_rustls::MakeRustlsConnect;

const STREAM_CHUNK_ROWS: usize = 500;

/// Native PostgreSQL & wire-compatible driver.
#[derive(Debug, Default)]
pub struct PostgresDriver {
    types: PostgresTypeSystem,
    introspector: PostgresIntrospector,
    ddl: PostgresDdlGenerator,
    explain: PostgresExplainProvider,
}

impl PostgresDriver {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl DatabaseDriver for PostgresDriver {
    fn dialect(&self) -> DialectId {
        DialectId::PostgreSql
    }

    fn supported_dialects(&self) -> Vec<DialectId> {
        vec![
            DialectId::PostgreSql,
            DialectId::CockroachDb,
            DialectId::Redshift,
            DialectId::Greenplum,
            DialectId::YugabyteDb,
        ]
    }

    async fn connect(&self, ctx: ConnectContext) -> Result<Arc<dyn SessionHandle>> {
        let mut pg_cfg = tokio_postgres::Config::new();
        pg_cfg.host(&ctx.effective_host);
        if ctx.effective_port > 0 {
            pg_cfg.port(ctx.effective_port);
        }
        if let Some(user) = &ctx.config.username {
            pg_cfg.user(user);
        }
        if let Some(pw) = &ctx.password {
            pg_cfg.password(pw.expose());
        }
        if let Some(db) = &ctx.config.database {
            pg_cfg.dbname(db);
        }
        pg_cfg.application_name("rudmes");
        pg_cfg.keepalives(true);
        pg_cfg.keepalives_idle(std::time::Duration::from_secs(30));
        pg_cfg.keepalives_interval(std::time::Duration::from_secs(10));
        pg_cfg.keepalives_retries(3);

        let tls_params = TlsClientParams {
            mode: ctx.config.tls_mode,
            ca_cert_path: ctx.config.tls_ca_cert_path.as_deref().map(PathBuf::from),
            client_cert_path: None,
            client_key_path: None,
        };
        let tls_cfg = build_tls_client_config(&tls_params)?;

        let alive = Arc::new(AtomicBool::new(true));
        let conn_alive = alive.clone();
        let (client, tls_active, cancel_tls) = match (ctx.config.tls_mode, tls_cfg) {
            (TlsMode::Disable, _) | (_, None) => {
                let (c, conn) = pg_cfg.connect(NoTls).await.map_err(map_pg_err)?;
                tokio::spawn(async move {
                    if let Err(err) = conn.await {
                        tracing::warn!(error = %err, "PostgreSQL connection closed");
                    }
                    conn_alive.store(false, Ordering::SeqCst);
                });
                (c, false, None)
            }
            (TlsMode::Prefer, Some(rustls_cfg)) => {
                let connector = MakeRustlsConnect::new((*rustls_cfg).clone());
                match pg_cfg.connect(connector).await {
                    Ok((c, conn)) => {
                        tokio::spawn(async move {
                            if let Err(err) = conn.await {
                                tracing::warn!(error = %err, "PostgreSQL TLS connection closed");
                            }
                            conn_alive.store(false, Ordering::SeqCst);
                        });
                        (c, true, Some(rustls_cfg))
                    }
                    Err(tls_err) => {
                        tracing::debug!(
                            error = %tls_err,
                            "TLS preferred negotiation failed; retrying without TLS"
                        );
                        let (c, conn) = pg_cfg.connect(NoTls).await.map_err(map_pg_err)?;
                        tokio::spawn(async move {
                            if let Err(err) = conn.await {
                                tracing::warn!(error = %err, "PostgreSQL connection closed");
                            }
                            conn_alive.store(false, Ordering::SeqCst);
                        });
                        (c, false, None)
                    }
                }
            }
            (_, Some(rustls_cfg)) => {
                let connector = MakeRustlsConnect::new((*rustls_cfg).clone());
                let (c, conn) = pg_cfg.connect(connector).await.map_err(map_pg_err)?;
                tokio::spawn(async move {
                    if let Err(err) = conn.await {
                        tracing::warn!(error = %err, "PostgreSQL TLS connection closed");
                    }
                    conn_alive.store(false, Ordering::SeqCst);
                });
                (c, true, Some(rustls_cfg))
            }
        };

        let cancel_token = client.cancel_token();
        Ok(Arc::new(PostgresSession {
            dialect: ctx.config.dialect,
            client: Mutex::new(Some(client)),
            cancel: Arc::new(PostgresCancelHandle {
                token: cancel_token,
                tls_cfg: cancel_tls,
            }),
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

struct PostgresCancelHandle {
    token: CancelToken,
    tls_cfg: Option<Arc<rustls::ClientConfig>>,
}

#[async_trait]
impl CancelHandle for PostgresCancelHandle {
    async fn cancel(&self) -> Result<()> {
        let res = match &self.tls_cfg {
            Some(cfg) => {
                self.token
                    .cancel_query(MakeRustlsConnect::new((**cfg).clone()))
                    .await
            }
            None => self.token.cancel_query(NoTls).await,
        };
        res.map_err(map_pg_err)
    }
}

struct PostgresSession {
    dialect: DialectId,
    client: Mutex<Option<Client>>,
    cancel: Arc<PostgresCancelHandle>,
    alive: Arc<AtomicBool>,
    tls_active: bool,
}

impl PostgresSession {
    fn map_err_and_track(&self, e: tokio_postgres::Error) -> AppError {
        if e.is_closed() {
            self.alive.store(false, Ordering::SeqCst);
        }
        map_pg_err(e)
    }
}

#[async_trait]
impl SessionHandle for PostgresSession {
    fn dialect(&self) -> DialectId {
        self.dialect
    }

    async fn ping(&self) -> Result<DiagnosticsReport> {
        let start = Instant::now();
        let res = self
            .execute("SELECT version(), current_database()", &[])
            .await?;
        let latency_ms = start.elapsed().as_secs_f64() * 1000.0;
        let server_version = res
            .rows
            .first()
            .and_then(|r| r.first())
            .map_or_else(|| "PostgreSQL".to_string(), SqlValue::to_display_string);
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
        let guard = self.client.lock().await;
        let client = guard
            .as_ref()
            .ok_or_else(|| AppError::new(ErrorCode::Connection, "PostgreSQL session closed"))?;
        if client.is_closed() {
            self.alive.store(false, Ordering::SeqCst);
            return Err(AppError::new(
                ErrorCode::Connection,
                "PostgreSQL connection closed by server",
            ));
        }

        let owned = OwnedPgParams::from_values(params);
        let refs = owned.as_refs();

        if is_non_row_command(sql) {
            let affected = client
                .execute(sql, &refs)
                .await
                .map_err(|e| self.map_err_and_track(e))?;
            return Ok(QueryResult {
                columns: Vec::new(),
                rows: Vec::new(),
                affected_rows: Some(affected),
                execution_ms: start.elapsed().as_secs_f64() * 1000.0,
            });
        }

        let rows = client
            .query(sql, &refs)
            .await
            .map_err(|e| self.map_err_and_track(e))?;
        let columns = rows.first().map(extract_columns).unwrap_or_default();
        let decoded: Vec<Vec<SqlValue>> = rows.iter().map(decode_pg_row).collect();

        Ok(QueryResult {
            columns,
            rows: decoded,
            affected_rows: None,
            execution_ms: start.elapsed().as_secs_f64() * 1000.0,
        })
    }

    async fn execute_stream(
        &self,
        sql: &str,
        params: &[SqlValue],
        tx: mpsc::Sender<Result<QueryBatch>>,
    ) -> Result<()> {
        let guard = self.client.lock().await;
        let client = guard
            .as_ref()
            .ok_or_else(|| AppError::new(ErrorCode::Connection, "PostgreSQL session closed"))?;
        if client.is_closed() {
            self.alive.store(false, Ordering::SeqCst);
            return Err(AppError::new(
                ErrorCode::Connection,
                "PostgreSQL connection closed by server",
            ));
        }

        let owned = OwnedPgParams::from_values(params);
        let refs = owned.as_refs();

        if is_non_row_command(sql) {
            let affected = client
                .execute(sql, &refs)
                .await
                .map_err(|e| self.map_err_and_track(e))?;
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

        let stmt = client
            .prepare(sql)
            .await
            .map_err(|e| self.map_err_and_track(e))?;
        let columns: Vec<ColumnMeta> = stmt
            .columns()
            .iter()
            .enumerate()
            .map(|(i, c)| ColumnMeta::new(c.name(), c.type_().name(), true, false, (i + 1) as u32))
            .collect();

        let stream = client
            .query_raw(&stmt, refs)
            .await
            .map_err(|e| self.map_err_and_track(e))?;
        futures_util::pin_mut!(stream);

        let mut chunk = Vec::with_capacity(STREAM_CHUNK_ROWS);
        while let Some(row) = stream
            .try_next()
            .await
            .map_err(|e| self.map_err_and_track(e))?
        {
            chunk.push(decode_pg_row(&row));
            if chunk.len() >= STREAM_CHUNK_ROWS {
                let batch = QueryBatch {
                    columns: columns.clone(),
                    rows: std::mem::take(&mut chunk),
                    affected_rows: None,
                    done: false,
                };
                if tx.send(Ok(batch)).await.is_err() {
                    return Ok(());
                }
            }
        }

        let _ = tx
            .send(Ok(QueryBatch {
                columns,
                rows: chunk,
                affected_rows: None,
                done: true,
            }))
            .await;
        Ok(())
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
        let sql = if read_only {
            "SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY"
        } else {
            "SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE"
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
        let dropped = self.client.lock().await.take();
        drop(dropped);
        self.alive.store(false, Ordering::SeqCst);
        Ok(())
    }
}

enum OwnedPgParam {
    Null,
    Bool(bool),
    I64(i64),
    F64(f64),
    Text(String),
    Bytes(Vec<u8>),
}

struct OwnedPgParams(Vec<OwnedPgParam>);

impl OwnedPgParams {
    fn from_values(params: &[SqlValue]) -> Self {
        Self(
            params
                .iter()
                .map(|v| match v {
                    SqlValue::Null => OwnedPgParam::Null,
                    SqlValue::Bool(b) => OwnedPgParam::Bool(*b),
                    SqlValue::I64(n) => OwnedPgParam::I64(*n),
                    SqlValue::F64(x) => OwnedPgParam::F64(*x),
                    SqlValue::Bytes(b) => OwnedPgParam::Bytes(b.clone()),
                    other => OwnedPgParam::Text(other.to_display_string()),
                })
                .collect(),
        )
    }

    fn as_refs(&self) -> Vec<&(dyn ToSql + Sync)> {
        self.0
            .iter()
            .map(|p| match p {
                OwnedPgParam::Null => &None::<String> as &(dyn ToSql + Sync),
                OwnedPgParam::Bool(b) => b as &(dyn ToSql + Sync),
                OwnedPgParam::I64(n) => n as &(dyn ToSql + Sync),
                OwnedPgParam::F64(x) => x as &(dyn ToSql + Sync),
                OwnedPgParam::Text(s) => s as &(dyn ToSql + Sync),
                OwnedPgParam::Bytes(b) => b as &(dyn ToSql + Sync),
            })
            .collect()
    }
}

fn is_non_row_command(sql: &str) -> bool {
    let first = sql
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    matches!(
        first.as_str(),
        "BEGIN"
            | "COMMIT"
            | "ROLLBACK"
            | "SET"
            | "DROP"
            | "CREATE"
            | "ALTER"
            | "TRUNCATE"
            | "GRANT"
            | "REVOKE"
    ) && !sql.to_ascii_uppercase().contains("RETURNING")
}

fn extract_columns(row: &Row) -> Vec<ColumnMeta> {
    row.columns()
        .iter()
        .enumerate()
        .map(|(i, c)| ColumnMeta::new(c.name(), c.type_().name(), true, false, (i + 1) as u32))
        .collect()
}

fn decode_pg_row(row: &Row) -> Vec<SqlValue> {
    let mut out = Vec::with_capacity(row.len());
    for (idx, col) in row.columns().iter().enumerate() {
        out.push(decode_pg_cell(row, idx, col.type_()));
    }
    out
}

fn decode_pg_cell(row: &Row, idx: usize, ty: &Type) -> SqlValue {
    match *ty {
        Type::BOOL => row
            .try_get::<_, Option<bool>>(idx)
            .ok()
            .flatten()
            .map_or(SqlValue::Null, SqlValue::Bool),
        Type::INT2 => row
            .try_get::<_, Option<i16>>(idx)
            .ok()
            .flatten()
            .map_or(SqlValue::Null, |v| SqlValue::I64(i64::from(v))),
        Type::INT4 => row
            .try_get::<_, Option<i32>>(idx)
            .ok()
            .flatten()
            .map_or(SqlValue::Null, |v| SqlValue::I64(i64::from(v))),
        Type::INT8 => row
            .try_get::<_, Option<i64>>(idx)
            .ok()
            .flatten()
            .map_or(SqlValue::Null, SqlValue::I64),
        Type::FLOAT4 => row
            .try_get::<_, Option<f32>>(idx)
            .ok()
            .flatten()
            .map_or(SqlValue::Null, |v| SqlValue::F64(f64::from(v))),
        Type::FLOAT8 => row
            .try_get::<_, Option<f64>>(idx)
            .ok()
            .flatten()
            .map_or(SqlValue::Null, SqlValue::F64),
        Type::BYTEA => row
            .try_get::<_, Option<Vec<u8>>>(idx)
            .ok()
            .flatten()
            .map_or(SqlValue::Null, SqlValue::Bytes),
        Type::JSON | Type::JSONB => row
            .try_get::<_, Option<serde_json::Value>>(idx)
            .ok()
            .flatten()
            .map_or(SqlValue::Null, |v| SqlValue::Json(v.to_string())),
        Type::DATE => row
            .try_get::<_, Option<NaiveDate>>(idx)
            .ok()
            .flatten()
            .map_or(SqlValue::Null, |v| SqlValue::Date(v.to_string())),
        Type::TIME => row
            .try_get::<_, Option<NaiveTime>>(idx)
            .ok()
            .flatten()
            .map_or(SqlValue::Null, |v| SqlValue::Time(v.to_string())),
        Type::TIMESTAMP => row
            .try_get::<_, Option<NaiveDateTime>>(idx)
            .ok()
            .flatten()
            .map_or(SqlValue::Null, |v| SqlValue::Timestamp(v.to_string())),
        Type::TIMESTAMPTZ => row
            .try_get::<_, Option<DateTime<Utc>>>(idx)
            .ok()
            .flatten()
            .map_or(SqlValue::Null, |v| SqlValue::Timestamp(v.to_rfc3339())),
        Type::TEXT_ARRAY | Type::VARCHAR_ARRAY => row
            .try_get::<_, Option<Vec<Option<String>>>>(idx)
            .ok()
            .flatten()
            .map_or(SqlValue::Null, |items| {
                SqlValue::Array(
                    items
                        .into_iter()
                        .map(|i| i.map_or(SqlValue::Null, SqlValue::Text))
                        .collect(),
                )
            }),
        Type::INT4_ARRAY => row
            .try_get::<_, Option<Vec<Option<i32>>>>(idx)
            .ok()
            .flatten()
            .map_or(SqlValue::Null, |items| {
                SqlValue::Array(
                    items
                        .into_iter()
                        .map(|i| i.map_or(SqlValue::Null, |n| SqlValue::I64(i64::from(n))))
                        .collect(),
                )
            }),
        _ => {
            if let Ok(opt) = row.try_get::<_, Option<String>>(idx) {
                opt.map_or(SqlValue::Null, SqlValue::Text)
            } else if let Ok(opt) = row.try_get::<_, Option<Vec<u8>>>(idx) {
                opt.map_or(SqlValue::Null, SqlValue::Bytes)
            } else {
                SqlValue::Text(format!("<{}>", ty.name()))
            }
        }
    }
}

fn map_pg_err(e: tokio_postgres::Error) -> AppError {
    if let Some(db_err) = e.as_db_error() {
        let state = db_err.code().code();
        let code = if state == "57014" {
            ErrorCode::QueryCancelled
        } else if state.starts_with("28") {
            ErrorCode::Authentication
        } else if state.starts_with("42") {
            ErrorCode::QuerySyntax
        } else {
            ErrorCode::Connection
        };
        let mut err = AppError::new(
            code,
            format!("PostgreSQL error ({state}): {}", db_err.message()),
        );
        if let Some(hint) = db_err.hint() {
            err = err.with_remediation(hint.to_string());
        }
        return err.with_source(e);
    }
    AppError::new(ErrorCode::Connection, format!("PostgreSQL error: {e}")).with_source(e)
}

#[derive(Debug, Default)]
struct PostgresTypeSystem;

impl TypeSystem for PostgresTypeSystem {
    fn dialect(&self) -> DialectId {
        DialectId::PostgreSql
    }
}

#[derive(Debug, Default)]
struct PostgresIntrospector;

#[async_trait]
impl CatalogIntrospector for PostgresIntrospector {
    async fn list_schemas(&self, session: &dyn SessionHandle) -> Result<Vec<SchemaInfo>> {
        let res = session
            .execute(
                "SELECT nspname FROM pg_catalog.pg_namespace
                 WHERE nspname NOT LIKE 'pg_toast%'
                   AND nspname NOT LIKE 'pg_temp%'
                   AND nspname <> 'information_schema'
                   AND nspname <> 'pg_catalog'
                 ORDER BY nspname",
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
        let sql = "
            SELECT c.relname, c.relkind::text, GREATEST(c.reltuples::bigint, 0) AS est,
                   obj_description(c.oid, 'pg_class')
            FROM pg_catalog.pg_class c
            JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
            WHERE n.nspname = $1
              AND c.relkind IN ('r', 'p', 'v', 'm', 'S')
            ORDER BY c.relkind, c.relname";
        let res = session
            .execute(sql, &[SqlValue::Text(schema.to_string())])
            .await?;
        let mut out = Vec::with_capacity(res.rows.len());
        for r in res.rows {
            let name = r
                .first()
                .map(SqlValue::to_display_string)
                .unwrap_or_default();
            let kind = match r.get(1).map(SqlValue::to_display_string).as_deref() {
                Some("v") => ObjectKind::View,
                Some("m") => ObjectKind::MaterializedView,
                Some("S") => ObjectKind::Sequence,
                _ => ObjectKind::Table,
            };
            let row_estimate = r.get(2).and_then(|v| match v {
                SqlValue::I64(n) => Some(*n),
                _ => None,
            });
            let comment = r
                .get(3)
                .filter(|v| !v.is_null())
                .map(SqlValue::to_display_string);
            out.push(ObjectSummary {
                catalog_name: String::new(),
                schema_name: schema.to_string(),
                name,
                kind,
                row_estimate,
                comment,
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
        let mut columns = Vec::new();
        let mut indexes = Vec::new();
        let mut foreign_keys = Vec::new();
        let mut ddl_source = None;

        if matches!(
            kind,
            ObjectKind::Table | ObjectKind::View | ObjectKind::MaterializedView
        ) && !matches!(level, IntrospectionLevel::Level1)
        {
            let col_sql = "
                SELECT a.attnum, a.attname, pg_catalog.format_type(a.atttypid, a.atttypmod),
                       NOT a.attnotnull AS is_nullable,
                       EXISTS (
                           SELECT 1 FROM pg_catalog.pg_index i
                           WHERE i.indrelid = c.oid AND i.indisprimary AND a.attnum = ANY(i.indkey)
                       ) AS is_pk,
                       pg_catalog.pg_get_expr(d.adbin, d.adrelid) AS def_expr,
                       (a.attgenerated <> '') AS is_gen,
                       col_description(c.oid, a.attnum)
                FROM pg_catalog.pg_attribute a
                JOIN pg_catalog.pg_class c ON c.oid = a.attrelid
                JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = c.oid AND d.adnum = a.attnum
                WHERE n.nspname = $1 AND c.relname = $2
                  AND a.attnum > 0 AND NOT a.attisdropped
                ORDER BY a.attnum";
            let res = session
                .execute(
                    col_sql,
                    &[SqlValue::Text(schema.into()), SqlValue::Text(name.into())],
                )
                .await?;
            for r in res.rows {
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
                    nullable: matches!(r.get(3), Some(SqlValue::Bool(true))),
                    primary_key: matches!(r.get(4), Some(SqlValue::Bool(true))),
                    default_expr: r
                        .get(5)
                        .filter(|v| !v.is_null())
                        .map(SqlValue::to_display_string),
                    is_generated: matches!(r.get(6), Some(SqlValue::Bool(true))),
                    comment: r
                        .get(7)
                        .filter(|v| !v.is_null())
                        .map(SqlValue::to_display_string),
                });
            }

            let idx_sql = "
                SELECT ic.relname, i.indisunique, i.indisprimary,
                       ARRAY(
                           SELECT a.attname::text
                           FROM unnest(i.indkey) WITH ORDINALITY AS k(attnum, ord)
                           JOIN pg_catalog.pg_attribute a ON a.attrelid = t.oid AND a.attnum = k.attnum
                           ORDER BY k.ord
                       )
                FROM pg_catalog.pg_index i
                JOIN pg_catalog.pg_class t ON t.oid = i.indrelid
                JOIN pg_catalog.pg_class ic ON ic.oid = i.indexrelid
                JOIN pg_catalog.pg_namespace n ON n.oid = t.relnamespace
                WHERE n.nspname = $1 AND t.relname = $2
                ORDER BY ic.relname";
            let idx_res = session
                .execute(
                    idx_sql,
                    &[SqlValue::Text(schema.into()), SqlValue::Text(name.into())],
                )
                .await?;
            for r in idx_res.rows {
                let cols = match r.get(3) {
                    Some(SqlValue::Array(items)) => {
                        items.iter().map(SqlValue::to_display_string).collect()
                    }
                    _ => Vec::new(),
                };
                indexes.push(CachedIndex {
                    name: r
                        .first()
                        .map(SqlValue::to_display_string)
                        .unwrap_or_default(),
                    columns: cols,
                    is_unique: matches!(r.get(1), Some(SqlValue::Bool(true))),
                    is_primary: matches!(r.get(2), Some(SqlValue::Bool(true))),
                });
            }

            let fk_sql = "
                SELECT con.conname,
                       ARRAY(SELECT a.attname::text FROM unnest(con.conkey) k
                             JOIN pg_catalog.pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = k),
                       fn.nspname, fc.relname,
                       ARRAY(SELECT a.attname::text FROM unnest(con.confkey) k
                             JOIN pg_catalog.pg_attribute a ON a.attrelid = con.confrelid AND a.attnum = k)
                FROM pg_catalog.pg_constraint con
                JOIN pg_catalog.pg_class tc ON tc.oid = con.conrelid
                JOIN pg_catalog.pg_namespace tn ON tn.oid = tc.relnamespace
                JOIN pg_catalog.pg_class fc ON fc.oid = con.confrelid
                JOIN pg_catalog.pg_namespace fn ON fn.oid = fc.relnamespace
                WHERE con.contype = 'f' AND tn.nspname = $1 AND tc.relname = $2
                ORDER BY con.conname";
            let fk_res = session
                .execute(
                    fk_sql,
                    &[SqlValue::Text(schema.into()), SqlValue::Text(name.into())],
                )
                .await?;
            for r in fk_res.rows {
                let from_cols = match r.get(1) {
                    Some(SqlValue::Array(items)) => {
                        items.iter().map(SqlValue::to_display_string).collect()
                    }
                    _ => Vec::new(),
                };
                let to_cols = match r.get(4) {
                    Some(SqlValue::Array(items)) => {
                        items.iter().map(SqlValue::to_display_string).collect()
                    }
                    _ => Vec::new(),
                };
                foreign_keys.push(CachedForeignKey {
                    constraint_name: r
                        .first()
                        .map(SqlValue::to_display_string)
                        .unwrap_or_default(),
                    from_columns: from_cols,
                    to_schema: r
                        .get(2)
                        .map(SqlValue::to_display_string)
                        .unwrap_or_default(),
                    to_table: r
                        .get(3)
                        .map(SqlValue::to_display_string)
                        .unwrap_or_default(),
                    to_columns: to_cols,
                    on_update: None,
                    on_delete: None,
                    is_virtual: false,
                });
            }

            if matches!(level, IntrospectionLevel::Level3)
                && matches!(kind, ObjectKind::View | ObjectKind::MaterializedView)
            {
                let v_res = session
                    .execute(
                        "SELECT pg_catalog.pg_get_viewdef(c.oid, true)
                         FROM pg_catalog.pg_class c
                         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                         WHERE n.nspname = $1 AND c.relname = $2",
                        &[SqlValue::Text(schema.into()), SqlValue::Text(name.into())],
                    )
                    .await?;
                ddl_source = v_res
                    .rows
                    .first()
                    .and_then(|r| r.first())
                    .filter(|v| !v.is_null())
                    .map(SqlValue::to_display_string);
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
        let sql = "
            SELECT n.nspname, c.relname, c.relkind::text, GREATEST(c.reltuples::bigint, 0) AS est,
                   obj_description(c.oid, 'pg_class')
            FROM pg_catalog.pg_class c
            JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
            WHERE n.nspname NOT LIKE 'pg_toast%'
              AND n.nspname NOT LIKE 'pg_temp%'
              AND n.nspname <> 'information_schema'
              AND n.nspname <> 'pg_catalog'
              AND c.relkind IN ('r', 'p', 'v', 'm', 'S')
            ORDER BY n.nspname, c.relkind, c.relname";
        let res = session.execute(sql, &[]).await?;
        let mut out = Vec::with_capacity(res.rows.len());
        for r in res.rows {
            let schema_name = r
                .first()
                .map(SqlValue::to_display_string)
                .unwrap_or_default();
            let name = r
                .get(1)
                .map(SqlValue::to_display_string)
                .unwrap_or_default();
            let kind = match r.get(2).map(SqlValue::to_display_string).as_deref() {
                Some("v") => ObjectKind::View,
                Some("m") => ObjectKind::MaterializedView,
                Some("S") => ObjectKind::Sequence,
                _ => ObjectKind::Table,
            };
            let row_estimate = r.get(3).and_then(|v| match v {
                SqlValue::I64(n) => Some(*n),
                _ => None,
            });
            let comment = r
                .get(4)
                .filter(|v| !v.is_null())
                .map(SqlValue::to_display_string);
            out.push(ObjectSummary {
                catalog_name: String::new(),
                schema_name,
                name,
                kind,
                row_estimate,
                comment,
            });
        }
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

        use std::collections::HashMap;

        let mut cols_by_table: HashMap<String, Vec<CachedColumn>> = HashMap::new();
        let col_sql = "
            SELECT c.relname, a.attnum, a.attname,
                   pg_catalog.format_type(a.atttypid, a.atttypmod),
                   NOT a.attnotnull AS is_nullable,
                   EXISTS (
                       SELECT 1 FROM pg_catalog.pg_index i
                       WHERE i.indrelid = c.oid AND i.indisprimary AND a.attnum = ANY(i.indkey)
                   ) AS is_pk,
                   pg_catalog.pg_get_expr(d.adbin, d.adrelid) AS def_expr,
                   (a.attgenerated <> '') AS is_gen,
                   col_description(c.oid, a.attnum)
            FROM pg_catalog.pg_attribute a
            JOIN pg_catalog.pg_class c ON c.oid = a.attrelid
            JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
            LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = c.oid AND d.adnum = a.attnum
            WHERE n.nspname = $1
              AND c.relkind IN ('r', 'p', 'v', 'm')
              AND a.attnum > 0 AND NOT a.attisdropped
            ORDER BY c.relname, a.attnum";
        let col_res = session
            .execute(col_sql, &[SqlValue::Text(schema.to_string())])
            .await?;
        for r in col_res.rows {
            let tbl = r
                .first()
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
                nullable: matches!(r.get(4), Some(SqlValue::Bool(true))),
                primary_key: matches!(r.get(5), Some(SqlValue::Bool(true))),
                default_expr: r
                    .get(6)
                    .filter(|v| !v.is_null())
                    .map(SqlValue::to_display_string),
                is_generated: matches!(r.get(7), Some(SqlValue::Bool(true))),
                comment: r
                    .get(8)
                    .filter(|v| !v.is_null())
                    .map(SqlValue::to_display_string),
            });
        }

        let mut idx_by_table: HashMap<String, Vec<CachedIndex>> = HashMap::new();
        let idx_sql = "
            SELECT t.relname, ic.relname, i.indisunique, i.indisprimary,
                   ARRAY(
                       SELECT a.attname::text
                       FROM unnest(i.indkey) WITH ORDINALITY AS k(attnum, ord)
                       JOIN pg_catalog.pg_attribute a ON a.attrelid = t.oid AND a.attnum = k.attnum
                       ORDER BY k.ord
                   )
            FROM pg_catalog.pg_index i
            JOIN pg_catalog.pg_class t ON t.oid = i.indrelid
            JOIN pg_catalog.pg_class ic ON ic.oid = i.indexrelid
            JOIN pg_catalog.pg_namespace n ON n.oid = t.relnamespace
            WHERE n.nspname = $1
            ORDER BY t.relname, ic.relname";
        let idx_res = session
            .execute(idx_sql, &[SqlValue::Text(schema.to_string())])
            .await?;
        for r in idx_res.rows {
            let tbl = r
                .first()
                .map(SqlValue::to_display_string)
                .unwrap_or_default();
            let cols = match r.get(4) {
                Some(SqlValue::Array(items)) => {
                    items.iter().map(SqlValue::to_display_string).collect()
                }
                _ => Vec::new(),
            };
            idx_by_table.entry(tbl).or_default().push(CachedIndex {
                name: r
                    .get(1)
                    .map(SqlValue::to_display_string)
                    .unwrap_or_default(),
                columns: cols,
                is_unique: matches!(r.get(2), Some(SqlValue::Bool(true))),
                is_primary: matches!(r.get(3), Some(SqlValue::Bool(true))),
            });
        }

        let mut fk_by_table: HashMap<String, Vec<CachedForeignKey>> = HashMap::new();
        let fk_sql = "
            SELECT tc.relname, con.conname,
                   ARRAY(SELECT a.attname::text FROM unnest(con.conkey) k
                         JOIN pg_catalog.pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = k),
                   fn.nspname, fc.relname,
                   ARRAY(SELECT a.attname::text FROM unnest(con.confkey) k
                         JOIN pg_catalog.pg_attribute a ON a.attrelid = con.confrelid AND a.attnum = k)
            FROM pg_catalog.pg_constraint con
            JOIN pg_catalog.pg_class tc ON tc.oid = con.conrelid
            JOIN pg_catalog.pg_namespace tn ON tn.oid = tc.relnamespace
            JOIN pg_catalog.pg_class fc ON fc.oid = con.confrelid
            JOIN pg_catalog.pg_namespace fn ON fn.oid = fc.relnamespace
            WHERE con.contype = 'f' AND tn.nspname = $1
            ORDER BY tc.relname, con.conname";
        let fk_res = session
            .execute(fk_sql, &[SqlValue::Text(schema.to_string())])
            .await?;
        for r in fk_res.rows {
            let tbl = r
                .first()
                .map(SqlValue::to_display_string)
                .unwrap_or_default();
            let from_cols = match r.get(2) {
                Some(SqlValue::Array(items)) => {
                    items.iter().map(SqlValue::to_display_string).collect()
                }
                _ => Vec::new(),
            };
            let to_cols = match r.get(5) {
                Some(SqlValue::Array(items)) => {
                    items.iter().map(SqlValue::to_display_string).collect()
                }
                _ => Vec::new(),
            };
            fk_by_table.entry(tbl).or_default().push(CachedForeignKey {
                constraint_name: r
                    .get(1)
                    .map(SqlValue::to_display_string)
                    .unwrap_or_default(),
                from_columns: from_cols,
                to_schema: r
                    .get(3)
                    .map(SqlValue::to_display_string)
                    .unwrap_or_default(),
                to_table: r
                    .get(4)
                    .map(SqlValue::to_display_string)
                    .unwrap_or_default(),
                to_columns: to_cols,
                on_update: None,
                on_delete: None,
                is_virtual: false,
            });
        }

        let mut out = Vec::with_capacity(objects.len());
        for obj in objects {
            let columns = cols_by_table.remove(&obj.name).unwrap_or_default();
            let indexes = idx_by_table.remove(&obj.name).unwrap_or_default();
            let foreign_keys = fk_by_table.remove(&obj.name).unwrap_or_default();
            out.push(TableDetailInfo {
                summary: obj.clone(),
                columns,
                indexes,
                foreign_keys,
                ddl_source: None,
            });
        }
        Ok(Some(out))
    }
}

#[derive(Debug, Default)]
struct PostgresDdlGenerator;

impl DdlGenerator for PostgresDdlGenerator {
    fn dialect(&self) -> DialectId {
        DialectId::PostgreSql
    }

    fn generate_create_table(&self, detail: &TableDetailInfo) -> String {
        let q_schema = quote_ident(DialectId::PostgreSql, &detail.summary.schema_name);
        let q_table = quote_ident(DialectId::PostgreSql, &detail.summary.name);
        let mut lines = Vec::new();
        for c in &detail.columns {
            let mut line = format!(
                "    {} {}",
                quote_ident(DialectId::PostgreSql, &c.name),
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
            .map(|c| quote_ident(DialectId::PostgreSql, &c.name))
            .collect();
        if !pk_cols.is_empty() {
            lines.push(format!("    PRIMARY KEY ({})", pk_cols.join(", ")));
        }
        format!(
            "CREATE TABLE {q_schema}.{q_table} (\n{}\n);",
            lines.join(",\n")
        )
    }
}

#[derive(Debug, Default)]
struct PostgresExplainProvider;

#[async_trait]
impl ExplainProvider for PostgresExplainProvider {
    async fn explain(
        &self,
        session: &dyn SessionHandle,
        sql: &str,
        analyze: bool,
    ) -> Result<ExplainNode> {
        let prefix = if analyze {
            "EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON)"
        } else {
            "EXPLAIN (FORMAT JSON)"
        };
        let res = session.execute(&format!("{prefix} {sql}"), &[]).await?;
        let raw = res
            .rows
            .first()
            .and_then(|r| r.first())
            .map(SqlValue::to_display_string)
            .unwrap_or_default();
        let parsed: serde_json::Value =
            serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null);
        if let Some(plan) = parsed
            .as_array()
            .and_then(|a| a.first())
            .and_then(|o| o.get("Plan"))
        {
            Ok(parse_pg_plan_node(plan))
        } else {
            Ok(ExplainNode {
                operator: "PLAN".to_string(),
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
}

fn parse_pg_plan_node(val: &serde_json::Value) -> ExplainNode {
    let operator = val
        .get("Node Type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("Node")
        .to_string();
    let relation = val
        .get("Relation Name")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    let children = val
        .get("Plans")
        .and_then(serde_json::Value::as_array)
        .map(|arr| arr.iter().map(parse_pg_plan_node).collect())
        .unwrap_or_default();

    ExplainNode {
        operator,
        relation,
        estimated_cost: val.get("Total Cost").and_then(serde_json::Value::as_f64),
        estimated_rows: val.get("Plan Rows").and_then(serde_json::Value::as_f64),
        actual_time_ms: val
            .get("Actual Total Time")
            .and_then(serde_json::Value::as_f64),
        actual_rows: val.get("Actual Rows").and_then(serde_json::Value::as_f64),
        detail: val.to_string(),
        children,
    }
}
