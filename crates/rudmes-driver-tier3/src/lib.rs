//! Feature-gated Tier-3 Database Driver Seams (`P6-06`, `#![forbid(unsafe_code)]`).
//!
//! Provides lightweight dialect registration, endpoint builders, and DDL/type
//! seams for Cassandra/ScyllaDB, Oracle, BigQuery, Snowflake, and Trino without
//! inflating the default desktop binary. Each engine is toggled independently
//! via Cargo features (`cassandra`, `oracle`, `bigquery`, `snowflake`, `trino`,
//! or `all-tier3`).

#![forbid(unsafe_code)]

use async_trait::async_trait;
use rudmes_core::{
    AppError, DataSourceConfig, DialectId, ErrorCode, IntrospectionLevel, ObjectKind, Result,
    quote_ident,
};
use rudmes_driver::{
    CatalogIntrospector, ConnectContext, DatabaseDriver, DdlGenerator, ExplainNode,
    ExplainProvider, ObjectSummary, SchemaInfo, SessionHandle, TableDetailInfo, TypeSystem,
};
use std::sync::Arc;

/// Builds a REST query endpoint URL for HTTP-backed Tier-3 warehouse engines.
#[must_use]
pub fn warehouse_endpoint_url(dialect: DialectId, account_or_host: &str, database: &str) -> String {
    match dialect {
        DialectId::BigQuery => format!(
            "https://bigquery.googleapis.com/bigquery/v2/projects/{account_or_host}/queries"
        ),
        DialectId::Snowflake => format!(
            "https://{account_or_host}.snowflakecomputing.com/api/v2/statements?database={database}"
        ),
        DialectId::Trino => format!("https://{account_or_host}/v1/statement"),
        DialectId::Oracle => format!("//{account_or_host}:1521/{database}"),
        DialectId::Cassandra => format!("cql://{account_or_host}:9042/{database}"),
        _ => format!("//{account_or_host}/{database}"),
    }
}

/// Shared feature-gated Tier-3 driver descriptor/seam.
#[derive(Debug)]
pub struct Tier3Driver {
    dialect: DialectId,
    feature_flag: &'static str,
    types: Tier3Types,
    introspect: Tier3Introspector,
    ddl: Tier3Ddl,
    explain: Tier3Explain,
}

impl Tier3Driver {
    #[must_use]
    pub const fn new(dialect: DialectId, feature_flag: &'static str) -> Self {
        Self {
            dialect,
            feature_flag,
            types: Tier3Types(dialect),
            introspect: Tier3Introspector,
            ddl: Tier3Ddl(dialect),
            explain: Tier3Explain(dialect),
        }
    }

    #[must_use]
    pub fn default_config(
        &self,
        name: impl Into<String>,
        host: impl Into<String>,
    ) -> DataSourceConfig {
        let mut cfg = DataSourceConfig::new(name, self.dialect);
        cfg.host = Some(host.into());
        cfg.port = self.dialect.default_port();
        cfg
    }
}

#[async_trait]
impl DatabaseDriver for Tier3Driver {
    fn dialect(&self) -> DialectId {
        self.dialect
    }

    async fn connect(&self, ctx: ConnectContext) -> Result<Arc<dyn SessionHandle>> {
        let host = ctx.effective_host;
        let db = ctx.config.database.unwrap_or_default();
        let endpoint = warehouse_endpoint_url(self.dialect, &host, &db);
        Err(AppError::new(
            ErrorCode::Config,
            format!(
                "{} Tier-3 wire session ({endpoint}) is feature-gated behind `--features {}`",
                self.dialect.display_name(),
                self.feature_flag
            ),
        )
        .with_remediation(
            "Configure the corresponding HTTP/native SDK feature before opening live Tier-3 sessions.",
        ))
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

#[derive(Debug)]
struct Tier3Types(DialectId);
impl TypeSystem for Tier3Types {
    fn dialect(&self) -> DialectId {
        self.0
    }
}

#[derive(Debug, Default)]
struct Tier3Introspector;
#[async_trait]
impl CatalogIntrospector for Tier3Introspector {
    async fn list_schemas(&self, _s: &dyn SessionHandle) -> Result<Vec<SchemaInfo>> {
        Ok(Vec::new())
    }

    async fn list_objects(
        &self,
        _s: &dyn SessionHandle,
        _schema: &str,
        _level: IntrospectionLevel,
    ) -> Result<Vec<ObjectSummary>> {
        Ok(Vec::new())
    }

    async fn introspect_object(
        &self,
        _s: &dyn SessionHandle,
        schema: &str,
        name: &str,
        kind: ObjectKind,
        _level: IntrospectionLevel,
    ) -> Result<TableDetailInfo> {
        Ok(TableDetailInfo {
            summary: ObjectSummary {
                catalog_name: String::new(),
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

#[derive(Debug)]
struct Tier3Ddl(DialectId);
impl DdlGenerator for Tier3Ddl {
    fn dialect(&self) -> DialectId {
        self.0
    }

    fn generate_create_table(&self, detail: &TableDetailInfo) -> String {
        let name = quote_ident(self.0, &detail.summary.name);
        let cols: Vec<String> = detail
            .columns
            .iter()
            .map(|c| format!("    {} {}", quote_ident(self.0, &c.name), c.data_type))
            .collect();
        format!("CREATE TABLE {name} (\n{}\n);", cols.join(",\n"))
    }
}

#[derive(Debug)]
struct Tier3Explain(DialectId);
#[async_trait]
impl ExplainProvider for Tier3Explain {
    async fn explain(
        &self,
        _s: &dyn SessionHandle,
        sql: &str,
        _analyze: bool,
    ) -> Result<ExplainNode> {
        Ok(ExplainNode {
            operator: format!("{} EXPLAIN", self.0.display_name().to_ascii_uppercase()),
            relation: None,
            estimated_cost: None,
            estimated_rows: None,
            actual_time_ms: None,
            actual_rows: None,
            detail: sql.trim().to_string(),
            children: Vec::new(),
        })
    }
}

/// Returns all Tier-3 drivers compiled in under the active Cargo features.
#[must_use]
pub fn enabled_tier3_drivers() -> Vec<Arc<dyn DatabaseDriver>> {
    #[allow(unused_mut)]
    let mut list: Vec<Arc<dyn DatabaseDriver>> = Vec::new();
    #[cfg(feature = "cassandra")]
    list.push(Arc::new(Tier3Driver::new(
        DialectId::Cassandra,
        "cassandra",
    )));
    #[cfg(feature = "oracle")]
    list.push(Arc::new(Tier3Driver::new(DialectId::Oracle, "oracle")));
    #[cfg(feature = "bigquery")]
    list.push(Arc::new(Tier3Driver::new(DialectId::BigQuery, "bigquery")));
    #[cfg(feature = "snowflake")]
    list.push(Arc::new(Tier3Driver::new(
        DialectId::Snowflake,
        "snowflake",
    )));
    #[cfg(feature = "trino")]
    list.push(Arc::new(Tier3Driver::new(DialectId::Trino, "trino")));
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_warehouse_endpoints_and_quotes_ddl() {
        assert_eq!(
            warehouse_endpoint_url(DialectId::BigQuery, "my-proj", "analytics"),
            "https://bigquery.googleapis.com/bigquery/v2/projects/my-proj/queries"
        );
        assert_eq!(
            warehouse_endpoint_url(DialectId::Snowflake, "xy12345", "PROD"),
            "https://xy12345.snowflakecomputing.com/api/v2/statements?database=PROD"
        );
        assert_eq!(
            warehouse_endpoint_url(DialectId::Trino, "trino.internal:8443", "hive"),
            "https://trino.internal:8443/v1/statement"
        );
        let drv = Tier3Driver::new(DialectId::BigQuery, "bigquery");
        let ddl = drv.ddl_generator().generate_create_table(&TableDetailInfo {
            summary: ObjectSummary {
                catalog_name: String::new(),
                schema_name: "ds".into(),
                name: "events".into(),
                kind: ObjectKind::Table,
                row_estimate: None,
                comment: None,
            },
            columns: Vec::new(),
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            ddl_source: None,
        });
        assert!(ddl.contains("CREATE TABLE `events`"));
    }
}
