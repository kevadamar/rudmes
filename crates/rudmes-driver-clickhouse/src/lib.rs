//! ClickHouse HTTP/HTTPS Driver (`P6-05`, `#![forbid(unsafe_code)]`).
//!
//! Uses `reqwest` + `rustls` (already in the workspace) against ClickHouse's
//! official HTTP interface (`8123`/`8443`) with `FORMAT JSONCompact`,
//! `system.tables`/`system.columns` introspection, `MergeTree` engine metadata,
//! and server-side `readonly=1` enforcement.

#![forbid(unsafe_code)]

use async_trait::async_trait;
use reqwest::Client;
use rudmes_core::{
    AppError, ColumnMeta, DataSourceConfig, DialectId, ErrorCode, IntrospectionLevel, ObjectKind,
    Result, SecretString, SqlValue, TlsMode, quote_ident,
};
use rudmes_driver::{
    CancelHandle, CatalogIntrospector, ConnectContext, DatabaseDriver, DdlGenerator,
    DiagnosticsReport, ExplainNode, ExplainProvider, ObjectSummary, QueryBatch, QueryResult,
    SchemaInfo, SessionHandle, TableDetailInfo, TypeSystem, clickhouse_list_tables_sql,
    is_mutating_sql,
};
use rudmes_storage::CachedColumn;
use serde_json::Value as JsonValue;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// ClickHouse driver over the native HTTP/HTTPS interface (`FORMAT JSONCompact`).
#[derive(Debug, Default)]
pub struct ClickHouseDriver {
    types: ClickHouseTypes,
    introspect: ClickHouseIntrospector,
    ddl: ClickHouseDdl,
    explain: ClickHouseExplain,
}

impl ClickHouseDriver {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn default_config(name: impl Into<String>, host: impl Into<String>) -> DataSourceConfig {
        let mut cfg = DataSourceConfig::new(name, DialectId::ClickHouse);
        cfg.host = Some(host.into());
        cfg.port = Some(8123);
        cfg.database = Some("default".to_string());
        cfg
    }
}

/// Builds the ClickHouse HTTP base endpoint URL without embedding credentials.
#[must_use]
pub fn build_endpoint_url(host: &str, port: u16, tls_mode: TlsMode) -> String {
    let scheme = match tls_mode {
        TlsMode::Disable => "http",
        TlsMode::Prefer | TlsMode::Require | TlsMode::VerifyCa | TlsMode::VerifyFull => "https",
    };
    let host_part = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    format!("{scheme}://{host_part}:{port}/")
}

/// Appends `FORMAT JSONCompact` when a read query lacks an explicit `FORMAT` clause.
#[must_use]
pub fn ensure_json_compact(sql: &str) -> String {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    let upper = trimmed.to_ascii_uppercase();
    if upper.contains(" FORMAT ") || is_mutating_sql(trimmed) {
        trimmed.to_string()
    } else {
        format!("{trimmed} FORMAT JSONCompact")
    }
}

/// Parses a ClickHouse `JSONCompact` payload into a [`QueryResult`].
pub fn parse_json_compact(body: &str, execution_ms: f64) -> Result<QueryResult> {
    if body.trim().is_empty() {
        return Ok(QueryResult {
            columns: Vec::new(),
            rows: Vec::new(),
            affected_rows: None,
            execution_ms,
        });
    }
    let val: JsonValue = serde_json::from_str(body).map_err(|e| {
        AppError::new(
            ErrorCode::QuerySyntax,
            format!("Invalid ClickHouse JSONCompact response: {e}"),
        )
    })?;
    let columns: Vec<ColumnMeta> = val
        .get("meta")
        .and_then(JsonValue::as_array)
        .map(|meta| {
            meta.iter()
                .enumerate()
                .map(|(i, m)| {
                    let name = m.get("name").and_then(JsonValue::as_str).unwrap_or("");
                    let ty = m
                        .get("type")
                        .and_then(JsonValue::as_str)
                        .unwrap_or("String");
                    ColumnMeta::new(name, ty, ty.starts_with("Nullable("), false, i as u32)
                })
                .collect()
        })
        .unwrap_or_default();

    let rows: Vec<Vec<SqlValue>> = val
        .get("data")
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(JsonValue::as_array)
                .map(|row| row.iter().map(json_to_sql).collect())
                .collect()
        })
        .unwrap_or_default();

    Ok(QueryResult {
        columns,
        rows,
        affected_rows: None,
        execution_ms,
    })
}

fn json_to_sql(v: &JsonValue) -> SqlValue {
    match v {
        JsonValue::Null => SqlValue::Null,
        JsonValue::Bool(b) => SqlValue::Bool(*b),
        JsonValue::Number(n) => {
            if let Some(i) = n.as_i64() {
                SqlValue::I64(i)
            } else {
                SqlValue::F64(n.as_f64().unwrap_or(0.0))
            }
        }
        JsonValue::String(s) => SqlValue::Text(s.clone()),
        other => SqlValue::Json(other.to_string()),
    }
}

#[async_trait]
impl DatabaseDriver for ClickHouseDriver {
    fn dialect(&self) -> DialectId {
        DialectId::ClickHouse
    }

    async fn connect(&self, ctx: ConnectContext) -> Result<Arc<dyn SessionHandle>> {
        let client = Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| {
                AppError::new(
                    ErrorCode::Connection,
                    format!("Failed to build ClickHouse HTTP client: {e}"),
                )
            })?;
        let endpoint =
            build_endpoint_url(&ctx.effective_host, ctx.effective_port, ctx.config.tls_mode);
        let database = ctx
            .config
            .database
            .clone()
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| "default".to_string());
        let tls_active = !matches!(ctx.config.tls_mode, TlsMode::Disable);

        let session = Arc::new(ClickHouseSession {
            client,
            endpoint,
            database,
            username: ctx.config.username.clone(),
            password: ctx.password.clone(),
            tls_active,
            read_only: Arc::new(AtomicBool::new(ctx.config.read_only)),
            alive: Arc::new(AtomicBool::new(true)),
            cancelled: Arc::new(AtomicBool::new(false)),
        });
        let _ = session.ping().await?;
        Ok(session)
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

struct ClickHouseSession {
    client: Client,
    endpoint: String,
    database: String,
    username: Option<String>,
    password: Option<SecretString>,
    tls_active: bool,
    read_only: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
}

struct ClickHouseCancelHandle {
    cancelled: Arc<AtomicBool>,
}

#[async_trait]
impl CancelHandle for ClickHouseCancelHandle {
    async fn cancel(&self) -> Result<()> {
        self.cancelled.store(true, Ordering::SeqCst);
        Ok(())
    }
}

#[async_trait]
impl SessionHandle for ClickHouseSession {
    fn dialect(&self) -> DialectId {
        DialectId::ClickHouse
    }

    async fn ping(&self) -> Result<DiagnosticsReport> {
        let start = Instant::now();
        let res = self.execute("SELECT version()", &[]).await?;
        let version = res
            .rows
            .first()
            .and_then(|r| r.first())
            .map(SqlValue::to_display_string)
            .map(|v| format!("ClickHouse {v}"))
            .unwrap_or_else(|| "ClickHouse".to_string());
        Ok(DiagnosticsReport {
            server_version: version,
            latency_ms: start.elapsed().as_secs_f64() * 1000.0,
            tls_active: self.tls_active,
            current_database: Some(self.database.clone()),
        })
    }

    async fn execute(&self, sql: &str, _params: &[SqlValue]) -> Result<QueryResult> {
        self.cancelled.store(false, Ordering::SeqCst);
        let ro = self.read_only.load(Ordering::SeqCst);
        if ro && is_mutating_sql(sql) {
            return Err(AppError::new(
                ErrorCode::ReadOnlyGuard,
                "Blocked mutating ClickHouse statement in Read-Only mode",
            ));
        }
        let body_sql = ensure_json_compact(sql);
        let start = Instant::now();
        let mut target_url = url::Url::parse(&self.endpoint).map_err(|e| {
            AppError::new(
                ErrorCode::Config,
                format!("Invalid ClickHouse endpoint URL: {e}"),
            )
        })?;
        {
            let mut pairs = target_url.query_pairs_mut();
            pairs.append_pair("database", self.database.as_str());
            if ro {
                pairs.append_pair("readonly", "1");
            }
        }
        let mut req = self.client.post(target_url).body(body_sql);
        if let Some(user) = self.username.as_deref().filter(|u| !u.is_empty()) {
            req = req.basic_auth(user, self.password.as_ref().map(SecretString::expose));
        }
        let resp = req.send().await.map_err(|e| {
            self.alive.store(false, Ordering::SeqCst);
            AppError::new(
                ErrorCode::Connection,
                format!("ClickHouse HTTP request failed: {e}"),
            )
        })?;
        let status = resp.status();
        let text = resp.text().await.map_err(|e| {
            AppError::new(
                ErrorCode::Connection,
                format!("Failed reading ClickHouse response body: {e}"),
            )
        })?;
        if !status.is_success() {
            return Err(AppError::new(
                ErrorCode::QuerySyntax,
                format!("ClickHouse HTTP {status}: {}", text.trim()),
            ));
        }
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        parse_json_compact(&text, ms)
    }

    async fn execute_stream(
        &self,
        sql: &str,
        params: &[SqlValue],
        tx: mpsc::Sender<Result<QueryBatch>>,
    ) -> Result<()> {
        let res = self.execute(sql, params).await?;
        if self.cancelled.load(Ordering::SeqCst) {
            return Err(AppError::new(
                ErrorCode::QueryCancelled,
                "ClickHouse query cancelled",
            ));
        }
        let _ = tx
            .send(Ok(QueryBatch {
                columns: res.columns,
                rows: res.rows,
                affected_rows: res.affected_rows,
                done: true,
            }))
            .await;
        Ok(())
    }

    async fn begin_transaction(&self) -> Result<()> {
        Err(AppError::new(
            ErrorCode::Config,
            "ClickHouse HTTP sessions run auto-commit statements",
        ))
    }

    async fn commit(&self) -> Result<()> {
        Ok(())
    }

    async fn rollback(&self) -> Result<()> {
        Ok(())
    }

    async fn set_read_only(&self, read_only: bool) -> Result<()> {
        self.read_only.store(read_only, Ordering::SeqCst);
        Ok(())
    }

    fn cancel_handle(&self) -> Arc<dyn CancelHandle> {
        Arc::new(ClickHouseCancelHandle {
            cancelled: self.cancelled.clone(),
        })
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    async fn close(&self) -> Result<()> {
        self.alive.store(false, Ordering::SeqCst);
        Ok(())
    }
}

#[derive(Debug, Default)]
struct ClickHouseTypes;
impl TypeSystem for ClickHouseTypes {
    fn dialect(&self) -> DialectId {
        DialectId::ClickHouse
    }
}

#[derive(Debug, Default)]
struct ClickHouseIntrospector;
#[async_trait]
impl CatalogIntrospector for ClickHouseIntrospector {
    async fn list_schemas(&self, session: &dyn SessionHandle) -> Result<Vec<SchemaInfo>> {
        let res = session
            .execute("SELECT name FROM system.databases ORDER BY name", &[])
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
        let res = session
            .execute(&clickhouse_list_tables_sql(schema), &[])
            .await?;
        Ok(res
            .rows
            .into_iter()
            .filter_map(|r| {
                let name = r.first()?.to_display_string();
                let engine = r.get(1).map(SqlValue::to_display_string);
                let row_estimate = r.get(2).and_then(|v| match v {
                    SqlValue::I64(n) => Some(*n),
                    SqlValue::Text(s) => s.parse().ok(),
                    _ => None,
                });
                Some(ObjectSummary {
                    catalog_name: String::new(),
                    schema_name: schema.to_string(),
                    name,
                    kind: ObjectKind::Table,
                    row_estimate,
                    comment: engine,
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
        let esc_db = schema.replace('\'', "''");
        let esc_tbl = name.replace('\'', "''");
        let col_sql = format!(
            "SELECT position, name, type, is_in_primary_key, default_expression, comment \
             FROM system.columns WHERE database = '{esc_db}' AND table = '{esc_tbl}' ORDER BY position"
        );
        let res = session.execute(&col_sql, &[]).await?;
        let columns: Vec<CachedColumn> = res
            .rows
            .into_iter()
            .enumerate()
            .map(|(i, r)| {
                let ty = r
                    .get(2)
                    .map(SqlValue::to_display_string)
                    .unwrap_or_default();
                let nullable = ty.starts_with("Nullable(");
                let pk = matches!(r.get(3), Some(SqlValue::I64(1)));
                let def = r
                    .get(4)
                    .map(SqlValue::to_display_string)
                    .filter(|s| !s.is_empty());
                let comment = r
                    .get(5)
                    .map(SqlValue::to_display_string)
                    .filter(|s| !s.is_empty());
                CachedColumn {
                    ordinal: i as u32,
                    name: r
                        .get(1)
                        .map(SqlValue::to_display_string)
                        .unwrap_or_default(),
                    data_type: ty,
                    nullable,
                    primary_key: pk,
                    default_expr: def,
                    is_generated: false,
                    comment,
                }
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
struct ClickHouseDdl;
impl DdlGenerator for ClickHouseDdl {
    fn dialect(&self) -> DialectId {
        DialectId::ClickHouse
    }

    fn generate_create_table(&self, detail: &TableDetailInfo) -> String {
        let db = quote_ident(DialectId::ClickHouse, &detail.summary.schema_name);
        let tbl = quote_ident(DialectId::ClickHouse, &detail.summary.name);
        let cols: Vec<String> = detail
            .columns
            .iter()
            .map(|c| {
                format!(
                    "    {} {}",
                    quote_ident(DialectId::ClickHouse, &c.name),
                    c.data_type
                )
            })
            .collect();
        let engine = detail
            .summary
            .comment
            .as_deref()
            .filter(|e| !e.is_empty())
            .unwrap_or("MergeTree()");
        format!(
            "CREATE TABLE {db}.{tbl} (\n{}\n) ENGINE = {engine};",
            cols.join(",\n")
        )
    }
}

#[derive(Debug, Default)]
struct ClickHouseExplain;
#[async_trait]
impl ExplainProvider for ClickHouseExplain {
    async fn explain(
        &self,
        session: &dyn SessionHandle,
        sql: &str,
        _analyze: bool,
    ) -> Result<ExplainNode> {
        let stmt = format!("EXPLAIN PLAN {sql}");
        let res = session.execute(&stmt, &[]).await?;
        let lines: Vec<String> = res
            .rows
            .iter()
            .filter_map(|r| r.first())
            .map(SqlValue::to_display_string)
            .collect();
        Ok(ExplainNode {
            operator: "CLICKHOUSE EXPLAIN PLAN".into(),
            relation: None,
            estimated_cost: None,
            estimated_rows: None,
            actual_time_ms: None,
            actual_rows: None,
            detail: lines.join("\n"),
            children: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_endpoint_and_parses_json_compact() {
        assert_eq!(
            build_endpoint_url("localhost", 8123, TlsMode::Disable),
            "http://localhost:8123/"
        );
        assert_eq!(
            build_endpoint_url("::1", 8443, TlsMode::VerifyFull),
            "https://[::1]:8443/"
        );
        assert_eq!(
            ensure_json_compact("SELECT 1;"),
            "SELECT 1 FORMAT JSONCompact"
        );
        assert_eq!(
            ensure_json_compact("SELECT 1 FORMAT TSV"),
            "SELECT 1 FORMAT TSV"
        );

        let body = r#"{"meta":[{"name":"id","type":"UInt64"},{"name":"name","type":"Nullable(String)"}],"data":[[1,"Ayu"],[2,null]]}"#;
        let res = parse_json_compact(body, 2.5).ok();
        assert_eq!(res.as_ref().map(|r| r.columns.len()), Some(2));
        assert_eq!(res.as_ref().map(|r| r.rows.len()), Some(2));
        assert_eq!(
            res.as_ref().and_then(|r| r.rows[1].get(1)),
            Some(&SqlValue::Null)
        );
    }
}
