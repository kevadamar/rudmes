//! MongoDB & DocumentDB Driver (`P6-03`, `#![forbid(unsafe_code)]`).
//!
//! Uses `mongodb 3.11` with `rustls-tls` (`aws_lc_rs` unified with the
//! workspace). Accepts JSON command objects (`find`, `aggregate`, `runCommand`,
//! `count`, `listCollections`) or compact Mongo shell expressions
//! (`db.users.find({"active": true})`) and returns flattened columns plus a
//! full `_doc` JSON column for tree inspection in `rudmes-ui`.

#![forbid(unsafe_code)]

use async_trait::async_trait;
use futures_util::TryStreamExt;
use mongodb::bson::{Bson, Document, doc};
use mongodb::options::{ClientOptions, Credential, ServerAddress, Tls, TlsOptions};
use mongodb::{Client, Database};
use rudmes_core::{
    AppError, ColumnMeta, DataSourceConfig, DialectId, ErrorCode, IntrospectionLevel, ObjectKind,
    Result, SqlValue, TlsMode,
};
use rudmes_driver::{
    CancelHandle, CatalogIntrospector, ConnectContext, DatabaseDriver, DdlGenerator,
    DiagnosticsReport, ExplainNode, ExplainProvider, ObjectSummary, QueryBatch, QueryResult,
    SchemaInfo, SessionHandle, TableDetailInfo, TypeSystem,
};
use rudmes_storage::CachedColumn;
use serde_json::Value as JsonValue;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use tokio::sync::mpsc;

const DEFAULT_FIND_LIMIT: i64 = 100;

/// MongoDB / DocumentDB driver (`mongodb 3.11` + `rustls`).
#[derive(Debug, Default)]
pub struct MongoDriver {
    types: MongoTypes,
    introspect: MongoIntrospector,
    ddl: MongoDdl,
    explain: MongoExplain,
}

impl MongoDriver {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn default_config(name: impl Into<String>, host: impl Into<String>) -> DataSourceConfig {
        let mut cfg = DataSourceConfig::new(name, DialectId::MongoDb);
        cfg.host = Some(host.into());
        cfg.port = Some(27017);
        cfg.database = Some("test".to_string());
        cfg
    }
}

/// Parsed MongoDB query command produced from console input.
#[derive(Debug, Clone, PartialEq)]
pub enum MongoQuery {
    ListCollections,
    Find {
        collection: String,
        filter: JsonValue,
        limit: i64,
    },
    Count {
        collection: String,
        filter: JsonValue,
    },
    Aggregate {
        collection: String,
        pipeline: Vec<JsonValue>,
    },
    RunCommand(JsonValue),
}

/// Parses JSON command payloads or compact `db.<collection>.find(...)` queries.
pub fn parse_mongo_query(raw: &str) -> Result<MongoQuery> {
    let trimmed = raw.trim().trim_end_matches(';').trim();
    if trimmed.is_empty() {
        return Err(AppError::new(
            ErrorCode::QuerySyntax,
            "MongoDB query cannot be empty",
        ));
    }

    if trimmed == "db.getCollectionNames()" {
        return Ok(MongoQuery::ListCollections);
    }

    if let Some(rest) = trimmed.strip_prefix("db.") {
        if let Some((coll, tail)) = rest.split_once(".find(")
            && let Some(arg) = tail.strip_suffix(')')
        {
            let filter = if arg.trim().is_empty() {
                JsonValue::Object(serde_json::Map::new())
            } else {
                serde_json::from_str::<JsonValue>(arg.trim()).map_err(|e| {
                    AppError::new(
                        ErrorCode::QuerySyntax,
                        format!("Invalid JSON filter in db.{coll}.find(): {e}"),
                    )
                })?
            };
            return Ok(MongoQuery::Find {
                collection: coll.trim().to_string(),
                filter,
                limit: DEFAULT_FIND_LIMIT,
            });
        }
        if let Some((coll, tail)) = rest.split_once(".countDocuments(")
            && let Some(arg) = tail.strip_suffix(')')
        {
            let filter = if arg.trim().is_empty() {
                JsonValue::Object(serde_json::Map::new())
            } else {
                serde_json::from_str::<JsonValue>(arg.trim()).map_err(|e| {
                    AppError::new(
                        ErrorCode::QuerySyntax,
                        format!("Invalid JSON filter in db.{coll}.countDocuments(): {e}"),
                    )
                })?
            };
            return Ok(MongoQuery::Count {
                collection: coll.trim().to_string(),
                filter,
            });
        }
    }

    let val: JsonValue = serde_json::from_str(trimmed).map_err(|e| {
        AppError::new(
            ErrorCode::QuerySyntax,
            format!("Expected JSON command or db.<coll>.find({{...}}): {e}"),
        )
    })?;
    let Some(obj) = val.as_object() else {
        return Err(AppError::new(
            ErrorCode::QuerySyntax,
            "MongoDB query must be a JSON object or db.<coll>.find() expression",
        ));
    };

    if obj.contains_key("listCollections") {
        return Ok(MongoQuery::ListCollections);
    }
    if let Some(coll) = obj.get("find").and_then(JsonValue::as_str) {
        let filter = obj
            .get("filter")
            .cloned()
            .unwrap_or_else(|| JsonValue::Object(serde_json::Map::new()));
        let limit = obj
            .get("limit")
            .and_then(JsonValue::as_i64)
            .unwrap_or(DEFAULT_FIND_LIMIT);
        return Ok(MongoQuery::Find {
            collection: coll.to_string(),
            filter,
            limit,
        });
    }
    if let Some(coll) = obj.get("count").and_then(JsonValue::as_str) {
        let filter = obj
            .get("query")
            .cloned()
            .unwrap_or_else(|| JsonValue::Object(serde_json::Map::new()));
        return Ok(MongoQuery::Count {
            collection: coll.to_string(),
            filter,
        });
    }
    if let Some(coll) = obj.get("aggregate").and_then(JsonValue::as_str) {
        let pipeline = obj
            .get("pipeline")
            .and_then(JsonValue::as_array)
            .cloned()
            .unwrap_or_default();
        return Ok(MongoQuery::Aggregate {
            collection: coll.to_string(),
            pipeline,
        });
    }
    if let Some(cmd) = obj.get("runCommand") {
        return Ok(MongoQuery::RunCommand(cmd.clone()));
    }
    Ok(MongoQuery::RunCommand(val))
}

/// Returns `true` when a raw MongoDB command object attempts a write or DDL operation.
#[must_use]
pub fn is_mutating_mongo_command(cmd: &JsonValue) -> bool {
    const MUTATING_KEYS: &[&str] = &[
        "insert",
        "update",
        "delete",
        "drop",
        "dropDatabase",
        "create",
        "createIndexes",
        "dropIndexes",
        "findAndModify",
        "renameCollection",
        "bulkWrite",
    ];
    cmd.as_object()
        .is_some_and(|obj| MUTATING_KEYS.iter().any(|k| obj.contains_key(*k)))
}

fn json_to_doc(val: &JsonValue) -> Result<Document> {
    let bson = Bson::try_from(val.clone()).map_err(|e| {
        AppError::new(
            ErrorCode::QuerySyntax,
            format!("Failed to convert JSON to BSON: {e}"),
        )
    })?;
    match bson {
        Bson::Document(d) => Ok(d),
        _ => Err(AppError::new(
            ErrorCode::QuerySyntax,
            "MongoDB command/filter must be a JSON object",
        )),
    }
}

fn bson_to_sql(val: &Bson) -> SqlValue {
    match val {
        Bson::Null | Bson::Undefined => SqlValue::Null,
        Bson::Boolean(b) => SqlValue::Bool(*b),
        Bson::Int32(n) => SqlValue::I64(i64::from(*n)),
        Bson::Int64(n) => SqlValue::I64(*n),
        Bson::Double(d) => SqlValue::F64(*d),
        Bson::String(s) => SqlValue::Text(s.clone()),
        Bson::ObjectId(oid) => SqlValue::Text(oid.to_hex()),
        Bson::DateTime(dt) => SqlValue::Timestamp(dt.to_string()),
        Bson::Binary(bin) => SqlValue::Bytes(bin.bytes.clone()),
        other => match serde_json::to_string(&other.clone().into_relaxed_extjson()) {
            Ok(j) => SqlValue::Json(j),
            Err(_) => SqlValue::Text(format!("{other:?}")),
        },
    }
}

fn docs_to_result(docs: Vec<Document>, execution_ms: f64) -> QueryResult {
    let mut keys = BTreeSet::new();
    for d in &docs {
        for k in d.keys() {
            keys.insert(k.clone());
        }
    }
    let mut ordered_keys: Vec<String> = Vec::with_capacity(keys.len());
    if keys.remove("_id") {
        ordered_keys.push("_id".to_string());
    }
    ordered_keys.extend(keys);

    let mut columns: Vec<ColumnMeta> = ordered_keys
        .iter()
        .enumerate()
        .map(|(i, k)| ColumnMeta::new(k, "bson", true, k == "_id", i as u32))
        .collect();
    columns.push(ColumnMeta::new(
        "_doc",
        "json",
        false,
        false,
        ordered_keys.len() as u32,
    ));

    let rows = docs
        .into_iter()
        .map(|d| {
            let mut row: Vec<SqlValue> = ordered_keys
                .iter()
                .map(|k| d.get(k).map_or(SqlValue::Null, bson_to_sql))
                .collect();
            let full_json = serde_json::to_string(&Bson::Document(d).into_relaxed_extjson())
                .unwrap_or_default();
            row.push(SqlValue::Json(full_json));
            row
        })
        .collect();

    QueryResult {
        columns,
        rows,
        affected_rows: None,
        execution_ms,
    }
}

#[async_trait]
impl DatabaseDriver for MongoDriver {
    fn dialect(&self) -> DialectId {
        DialectId::MongoDb
    }

    async fn connect(&self, ctx: ConnectContext) -> Result<Arc<dyn SessionHandle>> {
        let mut opts = ClientOptions::builder()
            .hosts(vec![ServerAddress::Tcp {
                host: ctx.effective_host.clone(),
                port: Some(ctx.effective_port),
            }])
            .build();
        opts.app_name = Some("rudmes".to_string());
        let db_name = ctx
            .config
            .database
            .clone()
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| "test".to_string());
        opts.default_database = Some(db_name.clone());

        if let Some(user) = ctx.config.username.as_deref().filter(|u| !u.is_empty()) {
            opts.credential = Some(
                Credential::builder()
                    .username(user.to_string())
                    .password(ctx.password.as_ref().map(|p| p.expose().to_string()))
                    .build(),
            );
        }

        let tls_active = !matches!(ctx.config.tls_mode, TlsMode::Disable);
        if tls_active {
            let tls_opts = TlsOptions::builder()
                .ca_file_path(
                    ctx.config
                        .tls_ca_cert_path
                        .as_deref()
                        .filter(|p| !p.is_empty())
                        .map(PathBuf::from),
                )
                .build();
            opts.tls = Some(Tls::Enabled(tls_opts));
        }

        let client = Client::with_options(opts).map_err(|e| {
            AppError::new(
                ErrorCode::Connection,
                format!("Invalid MongoDB connection options: {e}"),
            )
        })?;
        let db = client.database(&db_name);
        db.run_command(doc! { "ping": 1 }).await.map_err(|e| {
            AppError::new(
                ErrorCode::Connection,
                format!("Failed to connect to MongoDB server: {e}"),
            )
        })?;

        Ok(Arc::new(MongoSession {
            client,
            db,
            tls_active,
            read_only: Arc::new(AtomicBool::new(ctx.config.read_only)),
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

struct MongoSession {
    client: Client,
    db: Database,
    tls_active: bool,
    read_only: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
}

struct MongoCancelHandle {
    cancelled: Arc<AtomicBool>,
}

#[async_trait]
impl CancelHandle for MongoCancelHandle {
    async fn cancel(&self) -> Result<()> {
        self.cancelled.store(true, Ordering::SeqCst);
        Ok(())
    }
}

#[async_trait]
impl SessionHandle for MongoSession {
    fn dialect(&self) -> DialectId {
        DialectId::MongoDb
    }

    async fn ping(&self) -> Result<DiagnosticsReport> {
        let start = Instant::now();
        let info = self
            .db
            .run_command(doc! { "buildInfo": 1 })
            .await
            .map_err(|e| {
                self.alive.store(false, Ordering::SeqCst);
                AppError::new(ErrorCode::Connection, format!("MongoDB ping failed: {e}"))
            })?;
        let ver = info
            .get_str("version")
            .map(|v| format!("MongoDB {v}"))
            .unwrap_or_else(|_| "MongoDB".to_string());
        Ok(DiagnosticsReport {
            server_version: ver,
            latency_ms: start.elapsed().as_secs_f64() * 1000.0,
            tls_active: self.tls_active,
            current_database: Some(self.db.name().to_string()),
        })
    }

    async fn execute(&self, sql: &str, _params: &[SqlValue]) -> Result<QueryResult> {
        self.cancelled.store(false, Ordering::SeqCst);
        let parsed = parse_mongo_query(sql)?;
        let start = Instant::now();

        match parsed {
            MongoQuery::ListCollections => {
                let mut names = self.db.list_collection_names().await.map_err(|e| {
                    AppError::new(
                        ErrorCode::QuerySyntax,
                        format!("listCollections failed: {e}"),
                    )
                })?;
                names.sort();
                Ok(QueryResult {
                    columns: vec![ColumnMeta::new("collection", "text", false, true, 0)],
                    rows: names.into_iter().map(|n| vec![SqlValue::Text(n)]).collect(),
                    affected_rows: None,
                    execution_ms: start.elapsed().as_secs_f64() * 1000.0,
                })
            }
            MongoQuery::Find {
                collection,
                filter,
                limit,
            } => {
                let filter_doc = json_to_doc(&filter)?;
                let mut cursor = self
                    .db
                    .collection::<Document>(&collection)
                    .find(filter_doc)
                    .limit(limit.max(1))
                    .await
                    .map_err(|e| {
                        AppError::new(ErrorCode::QuerySyntax, format!("MongoDB find failed: {e}"))
                    })?;
                let mut docs = Vec::new();
                while let Some(doc) = cursor.try_next().await.map_err(|e| {
                    AppError::new(ErrorCode::QuerySyntax, format!("MongoDB cursor error: {e}"))
                })? {
                    if self.cancelled.load(Ordering::SeqCst) {
                        return Err(AppError::new(
                            ErrorCode::QueryCancelled,
                            "MongoDB query cancelled",
                        ));
                    }
                    docs.push(doc);
                }
                Ok(docs_to_result(docs, start.elapsed().as_secs_f64() * 1000.0))
            }
            MongoQuery::Count { collection, filter } => {
                let filter_doc = json_to_doc(&filter)?;
                let count = self
                    .db
                    .collection::<Document>(&collection)
                    .count_documents(filter_doc)
                    .await
                    .map_err(|e| {
                        AppError::new(ErrorCode::QuerySyntax, format!("MongoDB count failed: {e}"))
                    })?;
                Ok(QueryResult {
                    columns: vec![ColumnMeta::new("count", "integer", false, false, 0)],
                    rows: vec![vec![SqlValue::I64(count as i64)]],
                    affected_rows: None,
                    execution_ms: start.elapsed().as_secs_f64() * 1000.0,
                })
            }
            MongoQuery::Aggregate {
                collection,
                pipeline,
            } => {
                let mut stage_docs = Vec::with_capacity(pipeline.len());
                for stage in &pipeline {
                    stage_docs.push(json_to_doc(stage)?);
                }
                let mut cursor = self
                    .db
                    .collection::<Document>(&collection)
                    .aggregate(stage_docs)
                    .await
                    .map_err(|e| {
                        AppError::new(
                            ErrorCode::QuerySyntax,
                            format!("MongoDB aggregate failed: {e}"),
                        )
                    })?;
                let mut docs = Vec::new();
                while let Some(doc) = cursor.try_next().await.map_err(|e| {
                    AppError::new(ErrorCode::QuerySyntax, format!("MongoDB cursor error: {e}"))
                })? {
                    docs.push(doc);
                }
                Ok(docs_to_result(docs, start.elapsed().as_secs_f64() * 1000.0))
            }
            MongoQuery::RunCommand(cmd_json) => {
                if self.read_only.load(Ordering::SeqCst) && is_mutating_mongo_command(&cmd_json) {
                    return Err(AppError::new(
                        ErrorCode::ReadOnlyGuard,
                        "Blocked mutating MongoDB command in Read-Only mode",
                    ));
                }
                let cmd_doc = json_to_doc(&cmd_json)?;
                let out = self.db.run_command(cmd_doc).await.map_err(|e| {
                    AppError::new(
                        ErrorCode::QuerySyntax,
                        format!("MongoDB runCommand failed: {e}"),
                    )
                })?;
                Ok(docs_to_result(
                    vec![out],
                    start.elapsed().as_secs_f64() * 1000.0,
                ))
            }
        }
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
        Err(AppError::new(
            ErrorCode::Config,
            "Multi-document MongoDB session transactions require replica-set session binding",
        ))
    }

    async fn commit(&self) -> Result<()> {
        Err(AppError::new(
            ErrorCode::Config,
            "No active MongoDB transaction",
        ))
    }

    async fn rollback(&self) -> Result<()> {
        Err(AppError::new(
            ErrorCode::Config,
            "No active MongoDB transaction",
        ))
    }

    async fn set_read_only(&self, read_only: bool) -> Result<()> {
        self.read_only.store(read_only, Ordering::SeqCst);
        Ok(())
    }

    fn cancel_handle(&self) -> Arc<dyn CancelHandle> {
        Arc::new(MongoCancelHandle {
            cancelled: self.cancelled.clone(),
        })
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    async fn close(&self) -> Result<()> {
        self.alive.store(false, Ordering::SeqCst);
        self.client.clone().shutdown().await;
        Ok(())
    }
}

#[derive(Debug, Default)]
struct MongoTypes;
impl TypeSystem for MongoTypes {
    fn dialect(&self) -> DialectId {
        DialectId::MongoDb
    }
}

#[derive(Debug, Default)]
struct MongoIntrospector;
#[async_trait]
impl CatalogIntrospector for MongoIntrospector {
    async fn list_schemas(&self, session: &dyn SessionHandle) -> Result<Vec<SchemaInfo>> {
        let report = session.ping().await?;
        Ok(vec![SchemaInfo {
            catalog_name: String::new(),
            schema_name: report.current_database.unwrap_or_else(|| "test".into()),
        }])
    }

    async fn list_objects(
        &self,
        session: &dyn SessionHandle,
        schema: &str,
        _level: IntrospectionLevel,
    ) -> Result<Vec<ObjectSummary>> {
        let res = session.execute(r#"{"listCollections": 1}"#, &[]).await?;
        Ok(res
            .rows
            .into_iter()
            .filter_map(|r| r.into_iter().next())
            .map(|v| ObjectSummary {
                catalog_name: String::new(),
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
        session: &dyn SessionHandle,
        schema: &str,
        name: &str,
        kind: ObjectKind,
        _level: IntrospectionLevel,
    ) -> Result<TableDetailInfo> {
        let query = serde_json::json!({ "find": name, "limit": 5 }).to_string();
        let columns: Vec<CachedColumn> = session
            .execute(&query, &[])
            .await
            .map(|r| {
                r.columns
                    .into_iter()
                    .filter(|c| c.name != "_doc")
                    .enumerate()
                    .map(|(i, c)| CachedColumn {
                        ordinal: i as u32,
                        name: c.name,
                        data_type: c.data_type,
                        nullable: c.nullable,
                        primary_key: c.primary_key,
                        default_expr: None,
                        is_generated: false,
                        comment: None,
                    })
                    .collect()
            })
            .unwrap_or_default();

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
struct MongoDdl;
impl DdlGenerator for MongoDdl {
    fn dialect(&self) -> DialectId {
        DialectId::MongoDb
    }

    fn generate_create_table(&self, detail: &TableDetailInfo) -> String {
        format!("db.createCollection(\"{}\");", detail.summary.name)
    }
}

#[derive(Debug, Default)]
struct MongoExplain;
#[async_trait]
impl ExplainProvider for MongoExplain {
    async fn explain(
        &self,
        session: &dyn SessionHandle,
        sql: &str,
        _analyze: bool,
    ) -> Result<ExplainNode> {
        let parsed = serde_json::from_str::<JsonValue>(sql.trim())
            .unwrap_or_else(|_| serde_json::json!({ "find": sql.trim() }));
        let explain_cmd = serde_json::json!({ "explain": parsed }).to_string();
        let res = session.execute(&explain_cmd, &[]).await?;
        let detail = res
            .rows
            .first()
            .and_then(|r| r.last())
            .map(SqlValue::to_display_string)
            .unwrap_or_default();
        Ok(ExplainNode {
            operator: "MONGODB EXPLAIN".into(),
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
    fn parses_shell_and_json_queries_and_guards_writes() {
        let find = parse_mongo_query(r#"db.users.find({"active": true})"#);
        assert_eq!(
            find.ok(),
            Some(MongoQuery::Find {
                collection: "users".into(),
                filter: serde_json::json!({ "active": true }),
                limit: DEFAULT_FIND_LIMIT,
            })
        );
        assert_eq!(
            parse_mongo_query("db.getCollectionNames()").ok(),
            Some(MongoQuery::ListCollections)
        );
        assert!(is_mutating_mongo_command(
            &serde_json::json!({ "drop": "users" })
        ));
        assert!(!is_mutating_mongo_command(
            &serde_json::json!({ "ping": 1 })
        ));

        let doc = doc! { "_id": "u1", "name": "Ayu", "score": 42_i32 };
        let res = docs_to_result(vec![doc], 1.5);
        assert_eq!(res.columns[0].name, "_id");
        assert_eq!(res.columns.last().map(|c| c.name.as_str()), Some("_doc"));
        assert_eq!(res.rows.len(), 1);
    }
}
