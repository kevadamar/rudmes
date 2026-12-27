//! Redis & Valkey Driver (`P6-04`, `#![forbid(unsafe_code)]`).
//!
//! Uses synchronous `redis::Client` executed on Tokio's blocking pool so the
//! driver avoids duplicate async TLS stacks while supporting `redis://` and
//! verified `rediss://` (via `rustls` + native system roots).

#![forbid(unsafe_code)]

use async_trait::async_trait;
use redis::{Client, Connection, Value as RedisValue, cmd};
use rudmes_core::{
    AppError, ColumnMeta, DataSourceConfig, DialectId, ErrorCode, IntrospectionLevel, ObjectKind,
    Result, SecretString, SqlValue, TlsMode,
};
use rudmes_driver::{
    CancelHandle, CatalogIntrospector, ConnectContext, DatabaseDriver, DdlGenerator,
    DiagnosticsReport, ExplainNode, ExplainProvider, ObjectSummary, QueryBatch, QueryResult,
    RedisNamespaceNode, SchemaInfo, SessionHandle, TableDetailInfo, TypeSystem,
    build_redis_key_tree,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::mpsc;
use zeroize::Zeroizing;

const MAX_SCAN_KEYS: usize = 500;

/// Redis / Valkey driver exposing RESP command console and key namespace browsing.
#[derive(Debug, Default)]
pub struct RedisDriver {
    types: RedisTypes,
    introspect: RedisIntrospector,
    ddl: RedisDdl,
    explain: RedisExplain,
}

impl RedisDriver {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Organizes flat Redis keys into a browsable namespace tree (`:` separator).
    #[must_use]
    pub fn namespace_tree(keys: &[String], separator: char) -> RedisNamespaceNode {
        build_redis_key_tree(keys, separator)
    }

    /// Constructs a safe default config targeting Redis DB `0`.
    #[must_use]
    pub fn default_config(name: impl Into<String>, host: impl Into<String>) -> DataSourceConfig {
        let mut cfg = DataSourceConfig::new(name, DialectId::Redis);
        cfg.host = Some(host.into());
        cfg.port = Some(6379);
        cfg.database = Some("0".to_string());
        cfg
    }
}

/// Parses a Redis database index string (`""`, `"0"`..`"15"`, etc.).
pub fn parse_redis_db_index(raw: Option<&str>) -> Result<i64> {
    match raw.map(str::trim) {
        None | Some("") => Ok(0),
        Some(s) => {
            let idx = s.parse::<i64>().map_err(|_| {
                AppError::new(
                    ErrorCode::Config,
                    format!("Invalid Redis database index '{s}'; expected a non-negative integer"),
                )
            })?;
            if idx < 0 {
                return Err(AppError::new(
                    ErrorCode::Config,
                    "Redis database index cannot be negative",
                ));
            }
            Ok(idx)
        }
    }
}

/// Percent-encodes URL userinfo components so special characters never corrupt the URI.
fn encode_userinfo(input: &str) -> Zeroizing<String> {
    let mut out = Zeroizing::new(String::with_capacity(input.len()));
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            b => {
                let hex = format!("%{b:02X}");
                out.push_str(&hex);
            }
        }
    }
    out
}

/// Builds a zeroized Redis URI without ever logging plaintext credentials.
fn build_redis_uri(
    host: &str,
    port: u16,
    db_index: i64,
    username: Option<&str>,
    password: Option<&SecretString>,
    tls_mode: TlsMode,
) -> Zeroizing<String> {
    let scheme = match tls_mode {
        TlsMode::Disable => "redis",
        TlsMode::Prefer | TlsMode::Require | TlsMode::VerifyCa | TlsMode::VerifyFull => "rediss",
    };
    let host_part = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };

    let mut uri = Zeroizing::new(format!("{scheme}://"));
    let has_user = username.is_some_and(|u| !u.is_empty());
    let has_pass = password.is_some_and(|p| !p.is_empty());
    if has_user || has_pass {
        if let Some(u) = username.filter(|u| !u.is_empty()) {
            let enc = encode_userinfo(u);
            uri.push_str(&enc);
        }
        if let Some(p) = password.filter(|p| !p.is_empty()) {
            uri.push(':');
            let enc = encode_userinfo(p.expose());
            uri.push_str(&enc);
        }
        uri.push('@');
    }
    uri.push_str(&format!("{host_part}:{port}/{db_index}"));
    uri
}

/// Splits a Redis command line into arguments while honoring single/double quotes and backslash escapes.
pub fn parse_redis_command(input: &str) -> Result<Vec<String>> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut in_token = false;

    for ch in input.trim().chars() {
        if escaped {
            current.push(match ch {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                other => other,
            });
            escaped = false;
            in_token = true;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            in_token = true;
            continue;
        }
        match quote {
            Some(q) if ch == q => {
                quote = None;
                in_token = true;
            }
            Some(_) => {
                current.push(ch);
                in_token = true;
            }
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
                in_token = true;
            }
            None if ch.is_whitespace() => {
                if in_token {
                    tokens.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            None => {
                current.push(ch);
                in_token = true;
            }
        }
    }

    if escaped {
        return Err(AppError::new(
            ErrorCode::QuerySyntax,
            "Trailing backslash escape in Redis command",
        ));
    }
    if quote.is_some() {
        return Err(AppError::new(
            ErrorCode::QuerySyntax,
            "Unterminated quote in Redis command",
        ));
    }
    if in_token {
        tokens.push(current);
    }
    Ok(tokens)
}

/// Returns `true` when a Redis command mutates server state or executes arbitrary scripts.
#[must_use]
pub fn is_mutating_redis_command(command: &str) -> bool {
    matches!(
        command.to_ascii_uppercase().as_str(),
        "SET"
            | "SETEX"
            | "PSETEX"
            | "SETNX"
            | "MSET"
            | "MSETNX"
            | "DEL"
            | "UNLINK"
            | "FLUSHDB"
            | "FLUSHALL"
            | "EXPIRE"
            | "PEXPIRE"
            | "EXPIREAT"
            | "PEXPIREAT"
            | "PERSIST"
            | "RENAME"
            | "RENAMENX"
            | "INCR"
            | "INCRBY"
            | "INCRBYFLOAT"
            | "DECR"
            | "DECRBY"
            | "APPEND"
            | "HSET"
            | "HSETNX"
            | "HMSET"
            | "HDEL"
            | "HINCRBY"
            | "LPUSH"
            | "RPUSH"
            | "LPOP"
            | "RPOP"
            | "LSET"
            | "LREM"
            | "LTRIM"
            | "SADD"
            | "SREM"
            | "SPOP"
            | "ZADD"
            | "ZREM"
            | "ZINCRBY"
            | "XADD"
            | "XDEL"
            | "XTRIM"
            | "EVAL"
            | "EVALSHA"
            | "SCRIPT"
            | "CONFIG"
            | "SHUTDOWN"
            | "RESTORE"
            | "MIGRATE"
            | "SWAPDB"
            | "JSON.SET"
            | "JSON.DEL"
    )
}

#[async_trait]
impl DatabaseDriver for RedisDriver {
    fn dialect(&self) -> DialectId {
        DialectId::Redis
    }

    async fn connect(&self, ctx: ConnectContext) -> Result<Arc<dyn SessionHandle>> {
        let db_index = parse_redis_db_index(ctx.config.database.as_deref())?;
        let uri = build_redis_uri(
            &ctx.effective_host,
            ctx.effective_port,
            db_index,
            ctx.config.username.as_deref(),
            ctx.password.as_ref(),
            ctx.config.tls_mode,
        );
        let tls_active = !matches!(ctx.config.tls_mode, TlsMode::Disable);
        let read_only = ctx.config.read_only;

        let conn = tokio::task::spawn_blocking(move || -> Result<Connection> {
            let client = Client::open(uri.as_str()).map_err(|e| {
                AppError::new(
                    ErrorCode::Connection,
                    format!("Invalid Redis connection configuration: {e}"),
                )
            })?;
            let mut connection = client
                .get_connection_with_timeout(std::time::Duration::from_secs(10))
                .map_err(|e| {
                    AppError::new(
                        ErrorCode::Connection,
                        format!("Failed to connect to Redis server: {e}"),
                    )
                })?;
            let _ = connection.set_read_timeout(Some(std::time::Duration::from_secs(15)));
            let _ = connection.set_write_timeout(Some(std::time::Duration::from_secs(15)));
            let _: String = cmd("PING").query(&mut connection).map_err(|e| {
                AppError::new(
                    ErrorCode::Connection,
                    format!("Redis PING handshake failed: {e}"),
                )
            })?;
            Ok(connection)
        })
        .await
        .map_err(|e| {
            AppError::new(
                ErrorCode::Internal,
                format!("Redis connect worker panicked: {e}"),
            )
        })??;

        Ok(Arc::new(RedisSession {
            conn: Arc::new(Mutex::new(Some(conn))),
            db_index,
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

struct RedisSession {
    conn: Arc<Mutex<Option<Connection>>>,
    db_index: i64,
    tls_active: bool,
    read_only: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
}

struct RedisCancelHandle {
    cancelled: Arc<AtomicBool>,
}

#[async_trait]
impl CancelHandle for RedisCancelHandle {
    async fn cancel(&self) -> Result<()> {
        self.cancelled.store(true, Ordering::SeqCst);
        Ok(())
    }
}

fn redis_value_to_sql(val: RedisValue) -> SqlValue {
    match val {
        RedisValue::Nil => SqlValue::Null,
        RedisValue::Int(i) => SqlValue::I64(i),
        RedisValue::Double(d) => SqlValue::F64(d),
        RedisValue::Boolean(b) => SqlValue::Bool(b),
        RedisValue::BulkString(bytes) => match String::from_utf8(bytes) {
            Ok(text) => SqlValue::Text(text),
            Err(err) => SqlValue::Bytes(err.into_bytes()),
        },
        RedisValue::SimpleString(s) | RedisValue::VerbatimString { text: s, .. } => {
            SqlValue::Text(s)
        }
        RedisValue::Okay => SqlValue::Text("OK".to_string()),
        RedisValue::Array(items) | RedisValue::Set(items) => {
            SqlValue::Array(items.into_iter().map(redis_value_to_sql).collect())
        }
        RedisValue::Map(pairs) => {
            let mut obj = serde_json::Map::new();
            for (k, v) in pairs {
                let key = redis_value_to_sql(k).to_display_string();
                let val_str = redis_value_to_sql(v).to_display_string();
                obj.insert(key, serde_json::Value::String(val_str));
            }
            SqlValue::Json(serde_json::Value::Object(obj).to_string())
        }
        other => SqlValue::Text(format!("{other:?}")),
    }
}

fn redis_value_to_result(val: RedisValue, execution_ms: f64) -> QueryResult {
    match val {
        RedisValue::Array(items) | RedisValue::Set(items) => QueryResult {
            columns: vec![
                ColumnMeta::new("index", "integer", false, true, 0),
                ColumnMeta::new("value", "text", true, false, 1),
            ],
            rows: items
                .into_iter()
                .enumerate()
                .map(|(i, v)| vec![SqlValue::I64(i as i64), redis_value_to_sql(v)])
                .collect(),
            affected_rows: None,
            execution_ms,
        },
        RedisValue::Map(pairs) => QueryResult {
            columns: vec![
                ColumnMeta::new("field", "text", false, true, 0),
                ColumnMeta::new("value", "text", true, false, 1),
            ],
            rows: pairs
                .into_iter()
                .map(|(k, v)| vec![redis_value_to_sql(k), redis_value_to_sql(v)])
                .collect(),
            affected_rows: None,
            execution_ms,
        },
        other => QueryResult {
            columns: vec![ColumnMeta::new("result", "text", true, false, 0)],
            rows: vec![vec![redis_value_to_sql(other)]],
            affected_rows: None,
            execution_ms,
        },
    }
}

#[async_trait]
impl SessionHandle for RedisSession {
    fn dialect(&self) -> DialectId {
        DialectId::Redis
    }

    async fn ping(&self) -> Result<DiagnosticsReport> {
        let conn = self.conn.clone();
        let db_index = self.db_index;
        let tls_active = self.tls_active;
        let alive = self.alive.clone();

        tokio::task::spawn_blocking(move || {
            let start = Instant::now();
            let mut guard = conn
                .lock()
                .map_err(|_| AppError::new(ErrorCode::Internal, "Redis session lock poisoned"))?;
            let connection = guard
                .as_mut()
                .ok_or_else(|| AppError::new(ErrorCode::Connection, "Redis session is closed"))?;
            let _: String = cmd("PING").query(connection).map_err(|e| {
                alive.store(false, Ordering::SeqCst);
                AppError::new(ErrorCode::Connection, format!("Redis PING failed: {e}"))
            })?;
            let info: String = cmd("INFO")
                .arg("server")
                .query(connection)
                .unwrap_or_default();
            let server_version = info
                .lines()
                .find_map(|l| l.strip_prefix("redis_version:"))
                .map(|v| format!("Redis {}", v.trim()))
                .unwrap_or_else(|| "Redis".to_string());
            Ok(DiagnosticsReport {
                server_version,
                latency_ms: start.elapsed().as_secs_f64() * 1000.0,
                tls_active,
                current_database: Some(format!("db{db_index}")),
            })
        })
        .await
        .map_err(|e| {
            AppError::new(
                ErrorCode::Internal,
                format!("Redis ping worker panicked: {e}"),
            )
        })?
    }

    async fn execute(&self, sql: &str, params: &[SqlValue]) -> Result<QueryResult> {
        self.cancelled.store(false, Ordering::SeqCst);
        let mut tokens = parse_redis_command(sql)?;
        if tokens.is_empty() {
            return Err(AppError::new(
                ErrorCode::QuerySyntax,
                "Redis command cannot be empty",
            ));
        }
        for param in params {
            tokens.push(param.to_display_string());
        }
        if self.read_only.load(Ordering::SeqCst) && is_mutating_redis_command(&tokens[0]) {
            return Err(AppError::new(
                ErrorCode::ReadOnlyGuard,
                format!(
                    "Blocked mutating Redis command '{}' in Read-Only mode",
                    tokens[0].to_ascii_uppercase()
                ),
            ));
        }

        let conn = self.conn.clone();
        let alive = self.alive.clone();
        tokio::task::spawn_blocking(move || {
            let start = Instant::now();
            let mut guard = conn
                .lock()
                .map_err(|_| AppError::new(ErrorCode::Internal, "Redis session lock poisoned"))?;
            let connection = guard
                .as_mut()
                .ok_or_else(|| AppError::new(ErrorCode::Connection, "Redis session is closed"))?;
            let mut c = cmd(&tokens[0]);
            for arg in &tokens[1..] {
                c.arg(arg);
            }
            let value: RedisValue = c.query(connection).map_err(|e| {
                if e.is_io_error() || e.is_connection_dropped() {
                    alive.store(false, Ordering::SeqCst);
                }
                AppError::new(ErrorCode::QuerySyntax, format!("Redis command failed: {e}"))
            })?;
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            Ok(redis_value_to_result(value, ms))
        })
        .await
        .map_err(|e| {
            AppError::new(
                ErrorCode::Internal,
                format!("Redis query worker panicked: {e}"),
            )
        })?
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
                "Redis command cancelled",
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
        let _ = self.execute("MULTI", &[]).await?;
        Ok(())
    }

    async fn commit(&self) -> Result<()> {
        let _ = self.execute("EXEC", &[]).await?;
        Ok(())
    }

    async fn rollback(&self) -> Result<()> {
        let _ = self.execute("DISCARD", &[]).await?;
        Ok(())
    }

    async fn set_read_only(&self, read_only: bool) -> Result<()> {
        self.read_only.store(read_only, Ordering::SeqCst);
        Ok(())
    }

    fn cancel_handle(&self) -> Arc<dyn CancelHandle> {
        Arc::new(RedisCancelHandle {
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

#[derive(Debug, Default)]
struct RedisTypes;
impl TypeSystem for RedisTypes {
    fn dialect(&self) -> DialectId {
        DialectId::Redis
    }
}

#[derive(Debug, Default)]
struct RedisIntrospector;
#[async_trait]
impl CatalogIntrospector for RedisIntrospector {
    async fn list_schemas(&self, _session: &dyn SessionHandle) -> Result<Vec<SchemaInfo>> {
        Ok(vec![SchemaInfo {
            catalog_name: "redis".into(),
            schema_name: "db0".into(),
        }])
    }

    async fn list_objects(
        &self,
        session: &dyn SessionHandle,
        _schema: &str,
        _level: IntrospectionLevel,
    ) -> Result<Vec<ObjectSummary>> {
        let res = session
            .execute(&format!("SCAN 0 COUNT {MAX_SCAN_KEYS}"), &[])
            .await?;
        let mut keys = Vec::new();
        if let Some(row) = res.rows.get(1)
            && let Some(SqlValue::Array(items)) = row.get(1)
        {
            for item in items {
                keys.push(item.to_display_string());
            }
        }
        keys.sort();
        Ok(keys
            .into_iter()
            .map(|name| ObjectSummary {
                catalog_name: "redis".into(),
                schema_name: "db0".into(),
                name,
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
        let key_type = session
            .execute("TYPE", &[SqlValue::Text(name.to_string())])
            .await
            .ok()
            .and_then(|r| r.rows.first().and_then(|row| row.first()).cloned())
            .map(|v| v.to_display_string());
        let ttl = session
            .execute("TTL", &[SqlValue::Text(name.to_string())])
            .await
            .ok()
            .and_then(|r| r.rows.first().and_then(|row| row.first()).cloned())
            .map(|v| v.to_display_string());
        Ok(TableDetailInfo {
            summary: ObjectSummary {
                catalog_name: "redis".into(),
                schema_name: schema.to_string(),
                name: name.to_string(),
                kind,
                row_estimate: None,
                comment: Some(format!(
                    "type={}, ttl={}",
                    key_type.unwrap_or_else(|| "unknown".into()),
                    ttl.unwrap_or_else(|| "-1".into())
                )),
            },
            columns: Vec::new(),
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            ddl_source: None,
        })
    }
}

#[derive(Debug, Default)]
struct RedisDdl;
impl DdlGenerator for RedisDdl {
    fn dialect(&self) -> DialectId {
        DialectId::Redis
    }

    fn generate_create_table(&self, detail: &TableDetailInfo) -> String {
        format!(
            "-- Redis key `{}` ({:?})",
            detail.summary.name, detail.summary.comment
        )
    }
}

#[derive(Debug, Default)]
struct RedisExplain;
#[async_trait]
impl ExplainProvider for RedisExplain {
    async fn explain(
        &self,
        _session: &dyn SessionHandle,
        sql: &str,
        _analyze: bool,
    ) -> Result<ExplainNode> {
        Ok(ExplainNode {
            operator: "RESP COMMAND".into(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quoted_commands_and_escapes() {
        let tokens = parse_redis_command(r#"SET "user:42:name" "Alice \"A\" Smith""#);
        assert_eq!(
            tokens.ok(),
            Some(vec![
                "SET".to_string(),
                "user:42:name".to_string(),
                "Alice \"A\" Smith".to_string(),
            ])
        );
        assert!(parse_redis_command("SET 'unterminated").is_err());
        assert!(parse_redis_command("GET key\\").is_err());
    }

    #[test]
    fn guards_mutating_commands_and_builds_safe_uris() {
        assert!(is_mutating_redis_command("flushall"));
        assert!(is_mutating_redis_command("SET"));
        assert!(!is_mutating_redis_command("GET"));
        assert!(!is_mutating_redis_command("SCAN"));

        let secret = SecretString::new("p@ss:w/ord");
        let uri = build_redis_uri(
            "::1",
            6379,
            2,
            Some("admin"),
            Some(&secret),
            TlsMode::Require,
        );
        assert_eq!(uri.as_str(), "rediss://admin:p%40ss%3Aw%2Ford@[::1]:6379/2");
        assert_eq!(parse_redis_db_index(Some("3")).ok(), Some(3));
        assert!(parse_redis_db_index(Some("-1")).is_err());

        let tree = RedisDriver::namespace_tree(&["user:1:a".into(), "user:1:b".into()], ':');
        assert_eq!(tree.children["user"].children["1"].children.len(), 2);
    }
}
