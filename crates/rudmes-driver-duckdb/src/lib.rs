//! DuckDB & Zero-Import Parquet/CSV/JSON Driver (`P6-01`, `P6-14`, `#![forbid(unsafe_code)]`).
//!
//! Link with `--features native-duckdb` (`download-lib`) for live embedded
//! DuckDB execution over `.duckdb`, in-memory DBs, zero-import `.parquet`/`.csv`/`.json`
//! files, and cross-data-source federation joins; kept optional so the default
//! `rudmes` desktop binary remains `< 45 MiB`.

#![forbid(unsafe_code)]

use async_trait::async_trait;
use rudmes_core::{
    AppError, DataSourceConfig, DialectId, ErrorCode, IntrospectionLevel, ObjectKind, Result,
    SqlValue,
};
use rudmes_driver::{
    CancelHandle, CatalogIntrospector, ConnectContext, DatabaseDriver, DdlGenerator,
    DiagnosticsReport, ExplainNode, ExplainProvider, ObjectSummary, QueryBatch, QueryResult,
    SchemaInfo, SessionHandle, TableDetailInfo, TypeSystem, duckdb_cross_ds_join_sql,
    duckdb_direct_file_sql,
};
use std::sync::Arc;

/// DuckDB driver exposing zero-import `.parquet`/`.csv`/`.json` and cross-DB joins.
#[derive(Debug, Default)]
pub struct DuckDbDriver {
    types: DuckDbTypes,
    introspect: DuckDbIntrospector,
    ddl: DuckDbDdl,
    explain: DuckDbExplain,
}

impl DuckDbDriver {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Generates a direct query over a local `.parquet`, `.csv`, or `.json` file.
    #[must_use]
    pub fn direct_file_query(path: &str, limit: usize) -> String {
        duckdb_direct_file_sql(path, limit)
    }

    /// Generates a cross-data-source federation `JOIN` query template (`P6-14`).
    #[must_use]
    pub fn cross_ds_join(
        left_alias: &str,
        left_table: &str,
        left_key: &str,
        right_alias: &str,
        right_table: &str,
        right_key: &str,
        limit: usize,
    ) -> String {
        duckdb_cross_ds_join_sql(
            left_alias,
            left_table,
            left_key,
            right_alias,
            right_table,
            right_key,
            limit,
        )
    }

    #[must_use]
    pub fn default_config(name: impl Into<String>, file_path: Option<String>) -> DataSourceConfig {
        let mut cfg = DataSourceConfig::new(name, DialectId::DuckDb);
        cfg.file_path = file_path;
        cfg
    }
}

#[cfg(feature = "native-duckdb")]
mod native {
    use super::*;
    use duckdb::Connection;
    use duckdb::types::ValueRef;
    use rudmes_core::ColumnMeta;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;
    use tokio::sync::mpsc;

    pub struct NativeDuckDbSession {
        conn: Arc<Mutex<Option<Connection>>>,
        db_label: String,
        read_only: Arc<AtomicBool>,
        alive: Arc<AtomicBool>,
        cancelled: Arc<AtomicBool>,
    }

    struct DuckDbCancelHandle {
        cancelled: Arc<AtomicBool>,
    }

    #[async_trait]
    impl CancelHandle for DuckDbCancelHandle {
        async fn cancel(&self) -> Result<()> {
            self.cancelled.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    fn map_duckdb_val(val: ValueRef<'_>) -> SqlValue {
        match val {
            ValueRef::Null => SqlValue::Null,
            ValueRef::Boolean(b) => SqlValue::Bool(b),
            ValueRef::TinyInt(n) => SqlValue::I64(i64::from(n)),
            ValueRef::SmallInt(n) => SqlValue::I64(i64::from(n)),
            ValueRef::Int(n) => SqlValue::I64(i64::from(n)),
            ValueRef::BigInt(n) => SqlValue::I64(n),
            ValueRef::HugeInt(n) => SqlValue::Decimal(n.to_string()),
            ValueRef::UTinyInt(n) => SqlValue::I64(i64::from(n)),
            ValueRef::USmallInt(n) => SqlValue::I64(i64::from(n)),
            ValueRef::UInt(n) => SqlValue::I64(i64::from(n)),
            ValueRef::UBigInt(n) => SqlValue::Decimal(n.to_string()),
            ValueRef::Float(f) => SqlValue::F64(f64::from(f)),
            ValueRef::Double(f) => SqlValue::F64(f),
            ValueRef::Decimal(d) => SqlValue::Decimal(d.to_string()),
            ValueRef::Text(bytes) => SqlValue::Text(String::from_utf8_lossy(bytes).into_owned()),
            ValueRef::Blob(bytes) => SqlValue::Bytes(bytes.to_vec()),
            other => SqlValue::Text(format!("{other:?}")),
        }
    }

    pub async fn open_session(ctx: ConnectContext) -> Result<Arc<dyn SessionHandle>> {
        let path = ctx
            .config
            .file_path
            .clone()
            .or_else(|| ctx.config.database.clone())
            .unwrap_or_else(|| ":memory:".to_string());
        let label = path.clone();
        let read_only = ctx.config.read_only;

        let conn = tokio::task::spawn_blocking(move || -> Result<Connection> {
            let c = if path == ":memory:" {
                Connection::open_in_memory()
            } else {
                Connection::open(&path)
            }
            .map_err(|e| {
                AppError::new(
                    ErrorCode::Connection,
                    format!("Failed to open DuckDB '{path}': {e}"),
                )
            })?;
            Ok(c)
        })
        .await
        .map_err(|e| AppError::new(ErrorCode::Internal, format!("DuckDB worker failed: {e}")))??;

        Ok(Arc::new(NativeDuckDbSession {
            conn: Arc::new(Mutex::new(Some(conn))),
            db_label: label,
            read_only: Arc::new(AtomicBool::new(read_only)),
            alive: Arc::new(AtomicBool::new(true)),
            cancelled: Arc::new(AtomicBool::new(false)),
        }))
    }

    #[async_trait]
    impl SessionHandle for NativeDuckDbSession {
        fn dialect(&self) -> DialectId {
            DialectId::DuckDb
        }

        async fn ping(&self) -> Result<DiagnosticsReport> {
            let start = Instant::now();
            let res = self.execute("SELECT version()", &[]).await?;
            let ver = res
                .rows
                .first()
                .and_then(|r| r.first())
                .map(SqlValue::to_display_string)
                .map(|v| format!("DuckDB {v}"))
                .unwrap_or_else(|| "DuckDB".to_string());
            Ok(DiagnosticsReport {
                server_version: ver,
                latency_ms: start.elapsed().as_secs_f64() * 1000.0,
                tls_active: false,
                current_database: Some(self.db_label.clone()),
            })
        }

        async fn execute(&self, sql: &str, _params: &[SqlValue]) -> Result<QueryResult> {
            self.cancelled.store(false, Ordering::SeqCst);
            if self.read_only.load(Ordering::SeqCst) && rudmes_driver::is_mutating_sql(sql) {
                return Err(AppError::new(
                    ErrorCode::ReadOnlyGuard,
                    "Blocked mutating DuckDB statement in Read-Only mode",
                ));
            }
            let conn = self.conn.clone();
            let sql_owned = sql.to_string();
            tokio::task::spawn_blocking(move || -> Result<QueryResult> {
                let start = Instant::now();
                let guard = conn
                    .lock()
                    .map_err(|_| AppError::new(ErrorCode::Internal, "DuckDB lock poisoned"))?;
                let c = guard
                    .as_ref()
                    .ok_or_else(|| AppError::new(ErrorCode::Connection, "DuckDB session closed"))?;
                let mut stmt = c.prepare(&sql_owned).map_err(|e| {
                    AppError::new(
                        ErrorCode::QuerySyntax,
                        format!("DuckDB prepare failed: {e}"),
                    )
                })?;
                let mut rows_iter = stmt.query([]).map_err(|e| {
                    AppError::new(ErrorCode::QuerySyntax, format!("DuckDB query failed: {e}"))
                })?;
                let mut col_names: Vec<String> = Vec::new();
                let mut out_rows: Vec<Vec<SqlValue>> = Vec::new();
                while let Some(row) = rows_iter.next().map_err(|e| {
                    AppError::new(ErrorCode::QuerySyntax, format!("DuckDB row error: {e}"))
                })? {
                    if col_names.is_empty() {
                        let count = row.as_ref().column_count();
                        col_names = (0..count)
                            .map(|i| {
                                row.as_ref()
                                    .column_name(i)
                                    .map(|s| s.to_string())
                                    .unwrap_or_else(|_| format!("col_{i}"))
                            })
                            .collect();
                    }
                    let mut vals = Vec::with_capacity(col_names.len());
                    for i in 0..col_names.len() {
                        let v = row.get_ref(i).map(map_duckdb_val).unwrap_or(SqlValue::Null);
                        vals.push(v);
                    }
                    out_rows.push(vals);
                }
                let columns: Vec<ColumnMeta> = col_names
                    .into_iter()
                    .enumerate()
                    .map(|(i, n)| ColumnMeta::new(n, "duckdb", true, false, i as u32))
                    .collect();
                Ok(QueryResult {
                    columns,
                    rows: out_rows,
                    affected_rows: None,
                    execution_ms: start.elapsed().as_secs_f64() * 1000.0,
                })
            })
            .await
            .map_err(|e| AppError::new(ErrorCode::Internal, format!("DuckDB worker failed: {e}")))?
        }

        async fn execute_stream(
            &self,
            sql: &str,
            params: &[SqlValue],
            tx: mpsc::Sender<Result<QueryBatch>>,
        ) -> Result<()> {
            let res = self.execute(sql, params).await?;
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
            let _ = self.execute("BEGIN TRANSACTION", &[]).await?;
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
            self.read_only.store(read_only, Ordering::SeqCst);
            Ok(())
        }

        fn cancel_handle(&self) -> Arc<dyn CancelHandle> {
            Arc::new(DuckDbCancelHandle {
                cancelled: self.cancelled.clone(),
            })
        }

        fn is_alive(&self) -> bool {
            self.alive.load(Ordering::SeqCst)
        }

        async fn close(&self) -> Result<()> {
            self.alive.store(false, Ordering::SeqCst);
            if let Ok(mut guard) = self.conn.lock() {
                let _ = guard.take();
            }
            Ok(())
        }
    }
}

#[async_trait]
impl DatabaseDriver for DuckDbDriver {
    fn dialect(&self) -> DialectId {
        DialectId::DuckDb
    }

    async fn connect(&self, ctx: ConnectContext) -> Result<Arc<dyn SessionHandle>> {
        #[cfg(feature = "native-duckdb")]
        {
            native::open_session(ctx).await
        }
        #[cfg(not(feature = "native-duckdb"))]
        {
            let _ = ctx;
            Err(AppError::new(
                ErrorCode::Config,
                "DuckDB driver compiled without `--features native-duckdb` to preserve <45 MiB binary budget",
            )
            .with_remediation("Rebuild with `cargo build -p rudmes-driver-duckdb --features native-duckdb`."))
        }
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

#[derive(Debug, Default)]
struct DuckDbTypes;
impl TypeSystem for DuckDbTypes {
    fn dialect(&self) -> DialectId {
        DialectId::DuckDb
    }
}

#[derive(Debug, Default)]
struct DuckDbIntrospector;
#[async_trait]
impl CatalogIntrospector for DuckDbIntrospector {
    async fn list_schemas(&self, _s: &dyn SessionHandle) -> Result<Vec<SchemaInfo>> {
        Ok(vec![SchemaInfo {
            catalog_name: "memory".into(),
            schema_name: "main".into(),
        }])
    }
    async fn list_objects(
        &self,
        session: &dyn SessionHandle,
        schema: &str,
        _lvl: IntrospectionLevel,
    ) -> Result<Vec<ObjectSummary>> {
        let esc = schema.replace('\'', "''");
        let res = session
            .execute(
                &format!(
                    "SELECT table_name FROM information_schema.tables WHERE table_schema = '{esc}' ORDER BY table_name"
                ),
                &[],
            )
            .await?;
        Ok(res
            .rows
            .into_iter()
            .filter_map(|r| r.into_iter().next())
            .map(|v| ObjectSummary {
                catalog_name: "memory".into(),
                schema_name: schema.to_string(),
                name: v.to_display_string(),
                kind: ObjectKind::Table,
                row_estimate: None,
                comment: None,
            })
            .collect())
    }
    async fn introspect_object(
        &self,
        _s: &dyn SessionHandle,
        schema: &str,
        name: &str,
        kind: ObjectKind,
        _lvl: IntrospectionLevel,
    ) -> Result<TableDetailInfo> {
        Ok(TableDetailInfo {
            summary: ObjectSummary {
                catalog_name: "memory".into(),
                schema_name: schema.to_string(),
                name: name.to_string(),
                kind,
                row_estimate: None,
                comment: None,
            },
            columns: Vec::new(),
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            ddl_source: None,
        })
    }
}

#[derive(Debug, Default)]
struct DuckDbDdl;
impl DdlGenerator for DuckDbDdl {
    fn dialect(&self) -> DialectId {
        DialectId::DuckDb
    }
    fn generate_create_table(&self, detail: &TableDetailInfo) -> String {
        let cols: Vec<String> = detail
            .columns
            .iter()
            .map(|c| format!("    {} {}", c.name, c.data_type))
            .collect();
        format!(
            "CREATE TABLE {} (\n{}\n);",
            detail.summary.name,
            cols.join(",\n")
        )
    }
}

#[derive(Debug, Default)]
struct DuckDbExplain;
#[async_trait]
impl ExplainProvider for DuckDbExplain {
    async fn explain(
        &self,
        session: &dyn SessionHandle,
        sql: &str,
        analyze: bool,
    ) -> Result<ExplainNode> {
        let stmt = if analyze {
            format!("EXPLAIN ANALYZE {sql}")
        } else {
            format!("EXPLAIN {sql}")
        };
        let res = session.execute(&stmt, &[]).await?;
        let detail = res
            .rows
            .first()
            .and_then(|r| r.get(1).or_else(|| r.first()))
            .map(SqlValue::to_display_string)
            .unwrap_or_default();
        Ok(ExplainNode {
            operator: "DUCKDB PLAN".into(),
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

#[allow(dead_code)]
fn _type_witness(_: &dyn CancelHandle, _: QueryBatch, _: QueryResult, _: DiagnosticsReport) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_zero_import_and_federation_sql() {
        assert!(DuckDbDriver::direct_file_query("/tmp/sales.parquet", 50).contains("read_parquet"));
        let join = DuckDbDriver::cross_ds_join("pg", "users", "id", "my", "orders", "user_id", 100);
        assert!(join.contains("JOIN my.orders r"));
    }

    #[cfg(feature = "native-duckdb")]
    #[tokio::test]
    async fn native_duckdb_zero_import_csv_and_cross_table_join() {
        let tmp_csv = std::env::temp_dir().join("rudmes_duckdb_smoke.csv");
        let _ = std::fs::write(&tmp_csv, "id,name\n1,Ayu\n2,Budi\n");

        let drv = DuckDbDriver::new();
        let session = drv
            .connect(ConnectContext {
                config: DuckDbDriver::default_config("mem", Some(":memory:".into())),
                password: None,
                ssh_secret: None,
                effective_host: String::new(),
                effective_port: 0,
                host_key_prompt: None,
            })
            .await
            .expect("open duckdb");

        let ping = session.ping().await.expect("ping duckdb");
        assert!(ping.server_version.starts_with("DuckDB"));

        let csv_sql = DuckDbDriver::direct_file_query(tmp_csv.to_str().unwrap_or(""), 10);
        let csv_res = session.execute(&csv_sql, &[]).await.expect("read csv");
        assert_eq!(csv_res.rows.len(), 2);

        let _ = session
            .execute(
                "CREATE TABLE main.orders AS SELECT 1 AS user_id, 6800 AS total",
                &[],
            )
            .await
            .expect("create orders");
        let _ = session
            .execute(
                &format!(
                    "CREATE TABLE main.users AS SELECT * FROM read_csv_auto('{}')",
                    tmp_csv.to_str().unwrap_or("")
                ),
                &[],
            )
            .await
            .expect("create users");
        let join_sql =
            DuckDbDriver::cross_ds_join("main", "users", "id", "main", "orders", "user_id", 10);
        let joined = session.execute(&join_sql, &[]).await.expect("cross join");
        assert_eq!(joined.rows.len(), 1);

        let _ = std::fs::remove_file(&tmp_csv);
        session.close().await.expect("close");
    }
}
