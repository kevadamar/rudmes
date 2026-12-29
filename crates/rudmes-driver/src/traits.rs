//! Core driver abstraction traits mirroring DataGrip's proven extension seams.

use async_trait::async_trait;
use rudmes_core::{
    AppError, ColumnMeta, DataSourceConfig, DialectId, ErrorCode, IntrospectionLevel, ObjectKind,
    Result, SecretString, SqlValue,
};
use rudmes_ssh::HostKeyPromptFn;
use rudmes_storage::{CachedColumn, CachedForeignKey, CachedIndex};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

/// Resolved runtime secrets and target endpoint passed to a driver on connect.
///
/// If an SSH tunnel is enabled, `effective_host`/`effective_port` point to the
/// local loopback forwarder (`127.0.0.1:<port>`).
pub struct ConnectContext {
    pub config: DataSourceConfig,
    pub password: Option<SecretString>,
    pub ssh_secret: Option<SecretString>,
    pub effective_host: String,
    pub effective_port: u16,
    pub host_key_prompt: Option<HostKeyPromptFn>,
}

impl std::fmt::Debug for ConnectContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectContext")
            .field("ds_id", &self.config.id)
            .field("dialect", &self.config.dialect)
            .field("effective_host", &self.effective_host)
            .field("effective_port", &self.effective_port)
            .finish_non_exhaustive()
    }
}

/// Result of `Test Connection` diagnostics (`P1-09`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiagnosticsReport {
    pub server_version: String,
    pub latency_ms: f64,
    pub tls_active: bool,
    pub current_database: Option<String>,
}

/// A single streamed chunk of rows returned by query execution.
#[derive(Debug, Clone, PartialEq)]
pub struct QueryBatch {
    pub columns: Vec<ColumnMeta>,
    pub rows: Vec<Vec<SqlValue>>,
    pub affected_rows: Option<u64>,
    pub done: bool,
}

/// Complete collected query result (convenience wrapper over batches).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct QueryResult {
    pub columns: Vec<ColumnMeta>,
    pub rows: Vec<Vec<SqlValue>>,
    pub affected_rows: Option<u64>,
    pub execution_ms: f64,
}

/// Universal execution plan node produced by [`ExplainProvider`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExplainNode {
    pub operator: String,
    pub relation: Option<String>,
    pub estimated_cost: Option<f64>,
    pub estimated_rows: Option<f64>,
    pub actual_time_ms: Option<f64>,
    pub actual_rows: Option<f64>,
    pub detail: String,
    pub children: Vec<ExplainNode>,
}

/// Schema summary returned during introspection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaInfo {
    pub catalog_name: String,
    pub schema_name: String,
}

/// Object summary returned during Level-1 introspection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectSummary {
    pub catalog_name: String,
    pub schema_name: String,
    pub name: String,
    pub kind: ObjectKind,
    pub row_estimate: Option<i64>,
    pub comment: Option<String>,
}

/// Complete object detail returned during Level-2 / Level-3 introspection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableDetailInfo {
    pub summary: ObjectSummary,
    pub columns: Vec<CachedColumn>,
    pub indexes: Vec<CachedIndex>,
    pub foreign_keys: Vec<CachedForeignKey>,
    pub ddl_source: Option<String>,
}

/// Handle used to issue server-side cancellation for an active query.
#[async_trait]
pub trait CancelHandle: Send + Sync {
    /// Requests soft cancellation of the currently running statement without
    /// terminating the session (`KILL QUERY` / `pg_cancel_backend` / `sqlite3_interrupt`).
    async fn cancel(&self) -> Result<()>;

    /// Escalated hard termination when soft cancel fails or the server session is stuck
    /// (e.g. `KILL CONNECTION` on MySQL). Defaults to [`CancelHandle::cancel`].
    async fn force_kill(&self) -> Result<()> {
        self.cancel().await
    }
}

/// Dialect-level type mapping and identifier formatting seam.
pub trait TypeSystem: Send + Sync {
    /// Dialect handled by this type system.
    fn dialect(&self) -> DialectId;

    /// Quotes an identifier safely using dialect escaping rules.
    fn quote_ident(&self, ident: &str) -> String {
        rudmes_core::quote_ident(self.dialect(), ident)
    }

    /// Normalizes a driver type name for display and schema diffing.
    fn normalize_type(&self, raw_type: &str) -> String {
        raw_type.trim().to_ascii_lowercase()
    }
}

/// 3-level catalog introspection seam (`L1`, `L2`, `L3`, and fragment refresh).
#[async_trait]
pub trait CatalogIntrospector: Send + Sync {
    async fn list_schemas(&self, session: &dyn SessionHandle) -> Result<Vec<SchemaInfo>>;

    async fn list_objects(
        &self,
        session: &dyn SessionHandle,
        schema: &str,
        level: IntrospectionLevel,
    ) -> Result<Vec<ObjectSummary>>;

    async fn introspect_object(
        &self,
        session: &dyn SessionHandle,
        schema: &str,
        name: &str,
        kind: ObjectKind,
        level: IntrospectionLevel,
    ) -> Result<TableDetailInfo>;

    /// Fast server-wide Level-1 object discovery returning all tables/views across all
    /// non-system schemas in **one single SQL query** (avoiding 200+ round-trips on large
    /// multi-tenant servers). Returning `Ok(None)` falls back to per-schema [`Self::list_objects`].
    async fn list_all_objects_l1(
        &self,
        _session: &dyn SessionHandle,
    ) -> Result<Option<Vec<ObjectSummary>>> {
        Ok(None)
    }

    /// Bulk schema-wide introspection returning full [`TableDetailInfo`] for all tables/views
    /// in `schema` using a few schema-level metadata queries (instead of `3 × N` per-table
    /// round-trips). Returning `Ok(None)` falls back to per-object [`Self::introspect_object`].
    async fn introspect_schema_bulk(
        &self,
        _session: &dyn SessionHandle,
        _schema: &str,
        _objects: &[ObjectSummary],
        _level: IntrospectionLevel,
    ) -> Result<Option<Vec<TableDetailInfo>>> {
        Ok(None)
    }
}

/// Generates valid `CREATE TABLE` / `CREATE INDEX` DDL from introspected metadata.
pub trait DdlGenerator: Send + Sync {
    fn dialect(&self) -> DialectId;
    fn generate_create_table(&self, detail: &TableDetailInfo) -> String;
}

/// Executes and parses `EXPLAIN` / `EXPLAIN ANALYZE` plans into [`ExplainNode`].
#[async_trait]
pub trait ExplainProvider: Send + Sync {
    async fn explain(
        &self,
        session: &dyn SessionHandle,
        sql: &str,
        analyze: bool,
    ) -> Result<ExplainNode>;
}

/// Live database session owned by [`crate::ConnectionManager`].
#[async_trait]
pub trait SessionHandle: Send + Sync {
    fn dialect(&self) -> DialectId;

    /// Queries server version & connection latency without modifying state.
    async fn ping(&self) -> Result<DiagnosticsReport>;

    /// Executes a SQL statement with optional positional parameters.
    async fn execute(&self, sql: &str, params: &[SqlValue]) -> Result<QueryResult>;

    /// Executes a SQL statement and streams chunks over a bounded channel (`cap = 16`).
    async fn execute_stream(
        &self,
        sql: &str,
        params: &[SqlValue],
        tx: tokio::sync::mpsc::Sender<Result<QueryBatch>>,
    ) -> Result<()>;

    /// Begins an explicit transaction.
    async fn begin_transaction(&self) -> Result<()>;

    /// Commits the current transaction.
    async fn commit(&self) -> Result<()>;

    /// Rolls back the current transaction.
    async fn rollback(&self) -> Result<()>;

    /// Sets session read-only mode when supported by the server.
    async fn set_read_only(&self, read_only: bool) -> Result<()>;

    /// Returns a cloneable cancel handle for interrupting active statements.
    fn cancel_handle(&self) -> Arc<dyn CancelHandle>;

    /// Returns `true` if the underlying transport/protocol is still healthy.
    fn is_alive(&self) -> bool;

    /// Cleanly closes the underlying database connection.
    async fn close(&self) -> Result<()>;
}

/// Factory and capability descriptor for one database engine family.
#[async_trait]
pub trait DatabaseDriver: Send + Sync {
    /// Primary dialect identifier.
    fn dialect(&self) -> DialectId;

    /// All dialect aliases handled by this driver (e.g. Postgres also serves CockroachDB).
    fn supported_dialects(&self) -> Vec<DialectId> {
        vec![self.dialect()]
    }

    /// Opens a fresh authenticated session using `ctx`.
    async fn connect(&self, ctx: ConnectContext) -> Result<Arc<dyn SessionHandle>>;

    fn type_system(&self) -> &dyn TypeSystem;
    fn introspector(&self) -> &dyn CatalogIntrospector;
    fn ddl_generator(&self) -> &dyn DdlGenerator;
    fn explain_provider(&self) -> &dyn ExplainProvider;
}

/// Thread-safe registry mapping [`DialectId`] → [`DatabaseDriver`].
#[derive(Default)]
pub struct DriverRegistry {
    drivers: HashMap<DialectId, Arc<dyn DatabaseDriver>>,
}

impl std::fmt::Debug for DriverRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut dialects: Vec<DialectId> = self.drivers.keys().copied().collect();
        dialects.sort();
        f.debug_struct("DriverRegistry")
            .field("dialects", &dialects)
            .finish()
    }
}

impl DriverRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a driver for every dialect it declares in `supported_dialects()`.
    pub fn register(&mut self, driver: Arc<dyn DatabaseDriver>) {
        for dialect in driver.supported_dialects() {
            self.drivers.insert(dialect, driver.clone());
        }
    }

    /// Looks up the driver for `dialect`.
    pub fn get(&self, dialect: DialectId) -> Result<Arc<dyn DatabaseDriver>> {
        self.drivers.get(&dialect).cloned().ok_or_else(|| {
            AppError::new(
                ErrorCode::Config,
                format!(
                    "No native driver registered yet for {}",
                    dialect.display_name()
                ),
            )
            .with_remediation(
                "This engine is scheduled in a later phase or requires a feature flag.",
            )
        })
    }

    /// Lists all registered dialects.
    #[must_use]
    pub fn registered_dialects(&self) -> Vec<DialectId> {
        let mut list: Vec<DialectId> = self.drivers.keys().copied().collect();
        list.sort();
        list
    }
}
