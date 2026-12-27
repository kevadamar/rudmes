//! Microsoft SQL Server & Azure SQL Driver (`P6-02`, `#![forbid(unsafe_code)]`).
//!
//! Uses `tiberius` over TDS 8.0 / `rustls` (strict certificate verification —
//! never calls `trust_cert()` implicitly) with `sys.*` introspection and
//! `SHOWPLAN_XML` explain support.

#![forbid(unsafe_code)]

use async_trait::async_trait;
use rudmes_core::{
    AppError, ColumnMeta, DataSourceConfig, DialectId, ErrorCode, IntrospectionLevel, ObjectKind,
    Result, SqlValue, TlsMode, quote_ident,
};
use rudmes_driver::{
    CancelHandle, CatalogIntrospector, ConnectContext, DatabaseDriver, DdlGenerator,
    DiagnosticsReport, ExplainNode, ExplainProvider, ObjectSummary, QueryBatch, QueryResult,
    SchemaInfo, SessionHandle, TableDetailInfo, TypeSystem, is_mutating_sql, mssql_list_tables_sql,
};
use rudmes_storage::CachedColumn;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use tiberius::{AuthMethod, Client, ColumnData, Config, EncryptionLevel, Row};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, mpsc};
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

const STREAM_CHUNK_ROWS: usize = 500;

/// Microsoft SQL Server / Azure SQL driver (`tiberius` + `rustls`).
#[derive(Debug, Default)]
pub struct MsSqlDriver {
    types: MsSqlTypes,
    introspect: MsSqlIntrospector,
    ddl: MsSqlDdl,
    explain: MsSqlExplain,
}

impl MsSqlDriver {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn default_config(name: impl Into<String>, host: impl Into<String>) -> DataSourceConfig {
        let mut cfg = DataSourceConfig::new(name, DialectId::MsSql);
        cfg.host = Some(host.into());
        cfg.port = Some(1433);
        cfg.database = Some("master".to_string());
        cfg
    }
}

/// Maps `rudmes` [`TlsMode`] to `tiberius` [`EncryptionLevel`] without bypassing cert checks.
#[must_use]
pub const fn map_tls_mode(mode: TlsMode) -> EncryptionLevel {
    match mode {
        TlsMode::Disable => EncryptionLevel::NotSupported,
        TlsMode::Prefer => EncryptionLevel::On,
        TlsMode::Require => EncryptionLevel::Required,
        TlsMode::VerifyCa | TlsMode::VerifyFull => EncryptionLevel::Strict,
    }
}

fn build_config(ctx: &ConnectContext) -> Config {
    let mut cfg = Config::new();
    cfg.host(&ctx.effective_host);
    cfg.port(ctx.effective_port);
    if let Some(db) = ctx.config.database.as_deref().filter(|d| !d.is_empty()) {
        cfg.database(db);
    }
    cfg.application_name("rudmes");
    cfg.readonly(ctx.config.read_only);
    cfg.encryption(map_tls_mode(ctx.config.tls_mode));
    if let Some(ca_path) = ctx
        .config
        .tls_ca_cert_path
        .as_deref()
        .filter(|p| !p.is_empty())
    {
        cfg.trust_cert_ca(ca_path);
    }

    if let Some(user) = ctx.config.username.as_deref().filter(|u| !u.is_empty()) {
        let pass = ctx.password.as_ref().map(|p| p.expose()).unwrap_or("");
        cfg.authentication(AuthMethod::sql_server(user, pass));
    }
    cfg
}

#[async_trait]
impl DatabaseDriver for MsSqlDriver {
    fn dialect(&self) -> DialectId {
        DialectId::MsSql
    }

    async fn connect(&self, ctx: ConnectContext) -> Result<Arc<dyn SessionHandle>> {
        let cfg = build_config(&ctx);
        let addr = cfg.get_addr();
        let tls_active = !matches!(ctx.config.tls_mode, TlsMode::Disable);
        let db_name = ctx.config.database.clone();
        let read_only = ctx.config.read_only;

        let tcp = TcpStream::connect(&addr).await.map_err(|e| {
            AppError::new(
                ErrorCode::Connection,
                format!("Failed to reach SQL Server at {addr}: {e}"),
            )
            .with_source(e)
        })?;
        let _ = tcp.set_nodelay(true);

        let client = Client::connect(cfg, tcp.compat_write())
            .await
            .map_err(|e| {
                AppError::new(
                    ErrorCode::Connection,
                    format!("SQL Server TDS login failed: {e}"),
                )
            })?;

        Ok(Arc::new(MsSqlSession {
            client: Arc::new(Mutex::new(Some(client))),
            current_db: db_name,
            tls_active,
            read_only: Arc::new(AtomicBool::new(read_only)),
            alive: Arc::new(AtomicBool::new(true)),
            cancelled: Arc::new(AtomicBool::new(false)),
        }))
    }

    fn type_system(&self) -> &dyn TypeSystem {
        &self.types
    }

    fn introspector(&self) -> &dyn CatalogIntrospector {
        &self.introspect
    }

    fn ddl_generator(&self) -> &dyn DdlGenerator {
        &self.ddl
    }

    fn explain_provider(&self) -> &dyn ExplainProvider {
        &self.explain
    }
}

struct MsSqlSession {
    client: Arc<Mutex<Option<Client<Compat<TcpStream>>>>>,
    current_db: Option<String>,
    tls_active: bool,
    read_only: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
}

struct MsSqlCancelHandle {
    cancelled: Arc<AtomicBool>,
}

#[async_trait]
impl CancelHandle for MsSqlCancelHandle {
    async fn cancel(&self) -> Result<()> {
        self.cancelled.store(true, Ordering::SeqCst);
        Ok(())
    }
}

fn decode_cell(data: &ColumnData<'static>) -> SqlValue {
    match data {
        ColumnData::U8(v) => v.map_or(SqlValue::Null, |n| SqlValue::I64(i64::from(n))),
        ColumnData::I16(v) => v.map_or(SqlValue::Null, |n| SqlValue::I64(i64::from(n))),
        ColumnData::I32(v) => v.map_or(SqlValue::Null, |n| SqlValue::I64(i64::from(n))),
        ColumnData::I64(v) => v.map_or(SqlValue::Null, SqlValue::I64),
        ColumnData::F32(v) => v.map_or(SqlValue::Null, |n| SqlValue::F64(f64::from(n))),
        ColumnData::F64(v) => v.map_or(SqlValue::Null, SqlValue::F64),
        ColumnData::Bit(v) => v.map_or(SqlValue::Null, SqlValue::Bool),
        ColumnData::String(v) => v
            .as_ref()
            .map_or(SqlValue::Null, |s| SqlValue::Text(s.to_string())),
        ColumnData::Guid(v) => v.map_or(SqlValue::Null, |g| SqlValue::Uuid(g.to_string())),
        ColumnData::Binary(v) => v
            .as_ref()
            .map_or(SqlValue::Null, |b| SqlValue::Bytes(b.to_vec())),
        ColumnData::Numeric(v) => v.map_or(SqlValue::Null, |n| SqlValue::Decimal(n.to_string())),
        ColumnData::Xml(v) => v
            .as_ref()
            .map_or(SqlValue::Null, |x| SqlValue::Text(x.to_string())),
        ColumnData::DateTime(v) => {
            v.map_or(SqlValue::Null, |d| SqlValue::Timestamp(format!("{d:?}")))
        }
        ColumnData::SmallDateTime(v) => {
            v.map_or(SqlValue::Null, |d| SqlValue::Timestamp(format!("{d:?}")))
        }
        ColumnData::Date(v) => v.map_or(SqlValue::Null, |d| SqlValue::Date(format!("{d:?}"))),
        ColumnData::Time(v) => v.map_or(SqlValue::Null, |t| SqlValue::Time(format!("{t:?}"))),
        ColumnData::DateTime2(v) => {
            v.map_or(SqlValue::Null, |d| SqlValue::Timestamp(format!("{d:?}")))
        }
        ColumnData::DateTimeOffset(v) => {
            v.map_or(SqlValue::Null, |d| SqlValue::Timestamp(format!("{d:?}")))
        }
    }
}

fn convert_rows(rows: &[Row]) -> (Vec<ColumnMeta>, Vec<Vec<SqlValue>>) {
    let Some(first) = rows.first() else {
        return (Vec::new(), Vec::new());
    };
    let columns: Vec<ColumnMeta> = first
        .columns()
        .iter()
        .enumerate()
        .map(|(i, c)| {
            ColumnMeta::new(
                c.name(),
                format!("{:?}", c.column_type()),
                true,
                false,
                i as u32,
            )
        })
        .collect();
    let decoded: Vec<Vec<SqlValue>> = rows
        .iter()
        .map(|row| row.cells().map(|(_, v)| decode_cell(v)).collect())
        .collect();
    (columns, decoded)
}

#[async_trait]
impl SessionHandle for MsSqlSession {
    fn dialect(&self) -> DialectId {
        DialectId::MsSql
    }

    async fn ping(&self) -> Result<DiagnosticsReport> {
        let start = Instant::now();
        let mut guard = self.client.lock().await;
        let client = guard
            .as_mut()
            .ok_or_else(|| AppError::new(ErrorCode::Connection, "SQL Server session is closed"))?;
        let res = client
            .simple_query("SELECT @@VERSION")
            .await
            .map_err(|e| {
                self.alive.store(false, Ordering::SeqCst);
                AppError::new(
                    ErrorCode::Connection,
                    format!("SQL Server ping failed: {e}"),
                )
            })?
            .into_row()
            .await
            .map_err(|e| {
                AppError::new(
                    ErrorCode::Connection,
                    format!("SQL Server ping read failed: {e}"),
                )
            })?;
        let server_version = res
            .and_then(|r| {
                r.get::<&str, _>(0)
                    .map(|s| s.lines().next().unwrap_or(s).to_string())
            })
            .unwrap_or_else(|| "SQL Server".to_string());
        Ok(DiagnosticsReport {
            server_version,
            latency_ms: start.elapsed().as_secs_f64() * 1000.0,
            tls_active: self.tls_active,
            current_database: self.current_db.clone(),
        })
    }

    async fn execute(&self, sql: &str, params: &[SqlValue]) -> Result<QueryResult> {
        self.cancelled.store(false, Ordering::SeqCst);
        if self.read_only.load(Ordering::SeqCst) && is_mutating_sql(sql) {
            return Err(AppError::new(
                ErrorCode::ReadOnlyGuard,
                "Blocked mutating T-SQL statement in Read-Only mode",
            ));
        }

        let start = Instant::now();
        let mut guard = self.client.lock().await;
        let client = guard
            .as_mut()
            .ok_or_else(|| AppError::new(ErrorCode::Connection, "SQL Server session is closed"))?;

        if params.is_empty() && is_mutating_sql(sql) {
            let outcome = client.execute(sql, &[]).await.map_err(|e| {
                AppError::new(
                    ErrorCode::QuerySyntax,
                    format!("SQL Server execute failed: {e}"),
                )
            })?;
            return Ok(QueryResult {
                columns: Vec::new(),
                rows: Vec::new(),
                affected_rows: Some(outcome.total()),
                execution_ms: start.elapsed().as_secs_f64() * 1000.0,
            });
        }

        let owned_params: Vec<String> = params.iter().map(SqlValue::to_display_string).collect();
        let param_refs: Vec<&dyn tiberius::ToSql> = owned_params
            .iter()
            .map(|s| s as &dyn tiberius::ToSql)
            .collect();
        let sets = client
            .query(sql, &param_refs)
            .await
            .map_err(|e| {
                AppError::new(
                    ErrorCode::QuerySyntax,
                    format!("SQL Server query failed: {e}"),
                )
            })?
            .into_results()
            .await
            .map_err(|e| {
                AppError::new(
                    ErrorCode::QuerySyntax,
                    format!("SQL Server fetch failed: {e}"),
                )
            })?;

        let (columns, rows) = sets.first().map(|s| convert_rows(s)).unwrap_or_default();

        Ok(QueryResult {
            columns,
            rows,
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
        let res = self.execute(sql, params).await?;
        if res.rows.is_empty() {
            let _ = tx
                .send(Ok(QueryBatch {
                    columns: res.columns,
                    rows: Vec::new(),
                    affected_rows: res.affected_rows,
                    done: true,
                }))
                .await;
            return Ok(());
        }

        let mut iter = res.rows.into_iter().peekable();
        while let Some(first) = iter.next() {
            if self.cancelled.load(Ordering::SeqCst) {
                return Err(AppError::new(
                    ErrorCode::QueryCancelled,
                    "SQL Server result stream cancelled",
                ));
            }
            let mut chunk = Vec::with_capacity(STREAM_CHUNK_ROWS);
            chunk.push(first);
            for _ in 1..STREAM_CHUNK_ROWS {
                if let Some(row) = iter.next() {
                    chunk.push(row);
                } else {
                    break;
                }
            }
            let done = iter.peek().is_none();
            if tx
                .send(Ok(QueryBatch {
                    columns: res.columns.clone(),
                    rows: chunk,
                    affected_rows: None,
                    done,
                }))
                .await
                .is_err()
            {
                break;
            }
        }
        Ok(())
    }

    async fn begin_transaction(&self) -> Result<()> {
        let _ = self.execute("BEGIN TRANSACTION", &[]).await?;
        Ok(())
    }

    async fn commit(&self) -> Result<()> {
        let _ = self.execute("COMMIT TRANSACTION", &[]).await?;
        Ok(())
    }

    async fn rollback(&self) -> Result<()> {
        let _ = self.execute("ROLLBACK TRANSACTION", &[]).await?;
        Ok(())
    }

    async fn set_read_only(&self, read_only: bool) -> Result<()> {
        self.read_only.store(read_only, Ordering::SeqCst);
        Ok(())
    }

    fn cancel_handle(&self) -> Arc<dyn CancelHandle> {
        Arc::new(MsSqlCancelHandle {
            cancelled: self.cancelled.clone(),
        })
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    async fn close(&self) -> Result<()> {
        self.alive.store(false, Ordering::SeqCst);
        let mut guard = self.client.lock().await;
        if let Some(client) = guard.take() {
            let _ = client.close().await;
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
struct MsSqlTypes;
impl TypeSystem for MsSqlTypes {
    fn dialect(&self) -> DialectId {
        DialectId::MsSql
    }
}

#[derive(Debug, Default)]
struct MsSqlIntrospector;
#[async_trait]
impl CatalogIntrospector for MsSqlIntrospector {
    async fn list_schemas(&self, session: &dyn SessionHandle) -> Result<Vec<SchemaInfo>> {
        let res = session
            .execute("SELECT name FROM sys.schemas ORDER BY name", &[])
            .await?;
        Ok(res
            .rows
            .into_iter()
            .filter_map(|r| r.into_iter().next())
            .map(|v| SchemaInfo {
                catalog_name: String::new(),
                schema_name: v.to_display_string(),
            })
            .collect())
    }

    async fn list_objects(
        &self,
        session: &dyn SessionHandle,
        schema: &str,
        _level: IntrospectionLevel,
    ) -> Result<Vec<ObjectSummary>> {
        let res = session.execute(mssql_list_tables_sql(), &[]).await?;
        Ok(res
            .rows
            .into_iter()
            .filter_map(|r| {
                let s = r.first()?.to_display_string();
                let name = r.get(1)?.to_display_string();
                if !schema.is_empty() && s != schema {
                    return None;
                }
                Some(ObjectSummary {
                    catalog_name: String::new(),
                    schema_name: s,
                    name,
                    kind: ObjectKind::Table,
                    row_estimate: None,
                    comment: None,
                })
            })
            .collect())
    }

    async fn introspect_object(
        &self,
        session: &dyn SessionHandle,
        schema: &str,
        name: &str,
        kind: ObjectKind,
        _level: IntrospectionLevel,
    ) -> Result<TableDetailInfo> {
        let col_sql = "SELECT c.column_id, c.name, ty.name, c.is_nullable, c.is_computed
            FROM sys.columns c
            JOIN sys.tables t ON t.object_id = c.object_id
            JOIN sys.schemas s ON s.schema_id = t.schema_id
            JOIN sys.types ty ON ty.user_type_id = c.user_type_id
            WHERE s.name = @P1 AND t.name = @P2
            ORDER BY c.column_id";
        let res = session
            .execute(
                col_sql,
                &[
                    SqlValue::Text(schema.to_string()),
                    SqlValue::Text(name.to_string()),
                ],
            )
            .await?;
        let columns: Vec<CachedColumn> = res
            .rows
            .into_iter()
            .enumerate()
            .map(|(i, r)| CachedColumn {
                ordinal: i as u32,
                name: r
                    .get(1)
                    .map(SqlValue::to_display_string)
                    .unwrap_or_default(),
                data_type: r
                    .get(2)
                    .map(SqlValue::to_display_string)
                    .unwrap_or_default(),
                nullable: matches!(r.get(3), Some(SqlValue::Bool(true))),
                primary_key: false,
                default_expr: None,
                is_generated: matches!(r.get(4), Some(SqlValue::Bool(true))),
                comment: None,
            })
            .collect();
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
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            ddl_source: None,
        })
    }
}

#[derive(Debug, Default)]
struct MsSqlDdl;
impl DdlGenerator for MsSqlDdl {
    fn dialect(&self) -> DialectId {
        DialectId::MsSql
    }

    fn generate_create_table(&self, detail: &TableDetailInfo) -> String {
        let schema = quote_ident(DialectId::MsSql, &detail.summary.schema_name);
        let name = quote_ident(DialectId::MsSql, &detail.summary.name);
        let cols: Vec<String> = detail
            .columns
            .iter()
            .map(|c| {
                let null_kw = if c.nullable { "NULL" } else { "NOT NULL" };
                format!(
                    "    {} {} {null_kw}",
                    quote_ident(DialectId::MsSql, &c.name),
                    c.data_type
                )
            })
            .collect();
        format!("CREATE TABLE {schema}.{name} (\n{}\n);", cols.join(",\n"))
    }
}

#[derive(Debug, Default)]
struct MsSqlExplain;
#[async_trait]
impl ExplainProvider for MsSqlExplain {
    async fn explain(
        &self,
        session: &dyn SessionHandle,
        sql: &str,
        _analyze: bool,
    ) -> Result<ExplainNode> {
        let _ = session.execute("SET SHOWPLAN_XML ON", &[]).await?;
        let plan_res = session.execute(sql, &[]).await;
        let _ = session.execute("SET SHOWPLAN_XML OFF", &[]).await;
        let res = plan_res?;
        let detail = res
            .rows
            .first()
            .and_then(|r| r.first())
            .map(SqlValue::to_display_string)
            .unwrap_or_default();
        Ok(ExplainNode {
            operator: "MSSQL SHOWPLAN_XML".into(),
            relation: None,
            estimated_cost: None,
            estimated_rows: None,
            actual_time_ms: None,
            actual_rows: None,
            detail,
            children: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_tls_modes_and_quotes_tsql_ddl() {
        assert_eq!(
            map_tls_mode(TlsMode::Disable),
            EncryptionLevel::NotSupported
        );
        assert_eq!(map_tls_mode(TlsMode::Prefer), EncryptionLevel::On);
        assert_eq!(map_tls_mode(TlsMode::Require), EncryptionLevel::Required);
        assert_eq!(map_tls_mode(TlsMode::VerifyFull), EncryptionLevel::Strict);

        let ddl = MsSqlDdl.generate_create_table(&TableDetailInfo {
            summary: ObjectSummary {
                catalog_name: String::new(),
                schema_name: "dbo".into(),
                name: "order]items".into(),
                kind: ObjectKind::Table,
                row_estimate: None,
                comment: None,
            },
            columns: vec![CachedColumn {
                ordinal: 0,
                name: "id".into(),
                data_type: "bigint".into(),
                nullable: false,
                primary_key: true,
                default_expr: None,
                is_generated: false,
                comment: None,
            }],
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            ddl_source: None,
        });
        assert!(ddl.contains("CREATE TABLE [dbo].[order]]items]"));
        assert!(ddl.contains("[id] bigint NOT NULL"));
    }
}
