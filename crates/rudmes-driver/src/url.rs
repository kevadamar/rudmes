//! URL & JDBC connection string parser (`P1-09`).
//!
//! Supports `postgres://`, `postgresql://`, `mysql://`, `mariadb://`,
//! `sqlite://`, `sqlite:path`, and `jdbc:*` forms. Never logs raw passwords.

use rudmes_core::{
    AppError, DataSourceConfig, DialectId, ErrorCode, Result, SecretString, TlsMode,
};
use url::Url;

/// Parses a connection URL or JDBC string into non-secret [`DataSourceConfig`]
/// plus an optional zeroized password (to be saved into OS Keychain).
pub fn parse_connection_url(raw: &str) -> Result<(DataSourceConfig, Option<SecretString>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::config("Connection URL cannot be empty"));
    }

    let normalized = trimmed.strip_prefix("jdbc:").unwrap_or(trimmed);

    // Handle SQLite shorthand (`sqlite::memory:`, `sqlite:/abs/path.db`, `sqlite:rel.db`).
    if let Some(rest) = normalized.strip_prefix("sqlite:") {
        return parse_sqlite_rest(rest);
    }

    let parsed = Url::parse(normalized).map_err(|e| {
        AppError::config(format!(
            "Invalid connection URL syntax: {}",
            rudmes_core::redact_secrets(trimmed)
        ))
        .with_remediation("Expected format: postgres://user:pass@host:5432/db or mysql://...")
        .with_source(e)
    })?;

    let dialect = match parsed.scheme().to_ascii_lowercase().as_str() {
        "postgres" | "postgresql" => DialectId::PostgreSql,
        "cockroach" | "cockroachdb" => DialectId::CockroachDb,
        "redshift" => DialectId::Redshift,
        "mysql" => DialectId::MySql,
        "mariadb" => DialectId::MariaDb,
        "duckdb" => DialectId::DuckDb,
        "sqlserver" | "mssql" => DialectId::MsSql,
        "mongodb" | "mongodb+srv" => DialectId::MongoDb,
        "redis" | "rediss" => DialectId::Redis,
        "clickhouse" => DialectId::ClickHouse,
        other => {
            return Err(AppError::new(
                ErrorCode::Config,
                format!("Unsupported connection URL scheme: '{other}'"),
            ));
        }
    };

    let host = parsed.host_str().map(str::to_string);
    let port = parsed.port().or_else(|| dialect.default_port());
    let database = {
        let p = parsed.path().trim_start_matches('/');
        if p.is_empty() {
            None
        } else {
            Some(p.to_string())
        }
    };
    let username = if parsed.username().is_empty() {
        None
    } else {
        Some(percent_decode_simple(parsed.username()))
    };
    let password = parsed
        .password()
        .map(|pw| SecretString::new(percent_decode_simple(pw)));

    let name = match (&host, &database) {
        (Some(h), Some(d)) => format!("{h}/{d}"),
        (Some(h), None) => h.clone(),
        _ => dialect.display_name().to_string(),
    };

    let mut cfg = DataSourceConfig::new(name, dialect);
    cfg.host = host;
    cfg.port = port;
    cfg.database = database;
    cfg.username = username;

    if parsed.scheme().eq_ignore_ascii_case("rediss") {
        cfg.tls_mode = TlsMode::Require;
    }

    for (key, value) in parsed.query_pairs() {
        match key.to_ascii_lowercase().as_str() {
            "sslmode" | "ssl-mode" | "tls" => {
                cfg.tls_mode = match value.to_ascii_lowercase().as_str() {
                    "disable" | "disabled" | "false" => TlsMode::Disable,
                    "prefer" | "preferred" => TlsMode::Prefer,
                    "require" | "required" | "true" => TlsMode::Require,
                    "verify-ca" | "verify_ca" => TlsMode::VerifyCa,
                    "verify-full" | "verify_full" | "verify_identity" => TlsMode::VerifyFull,
                    _ => cfg.tls_mode,
                };
            }
            "sslrootcert" | "sslca" if !value.is_empty() => {
                cfg.tls_ca_cert_path = Some(value.into_owned());
            }
            _ => {}
        }
    }

    Ok((cfg, password))
}

fn parse_sqlite_rest(rest: &str) -> Result<(DataSourceConfig, Option<SecretString>)> {
    let path = rest.strip_prefix("//").unwrap_or(rest);
    let path = path.split('?').next().unwrap_or(path);
    if path.is_empty() {
        return Err(AppError::config(
            "SQLite URL is missing a file path or ':memory:'",
        ));
    }
    let name = if path == ":memory:" {
        "SQLite (in-memory)".to_string()
    } else {
        std::path::Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("SQLite DB")
            .to_string()
    };
    let mut cfg = DataSourceConfig::new(name, DialectId::Sqlite);
    cfg.file_path = Some(path.to_string());
    cfg.tls_mode = TlsMode::Disable;
    Ok((cfg, None))
}

fn percent_decode_simple(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex_str, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_postgres_mysql_jdbc_and_sqlite_urls() {
        let (pg, pw) = parse_connection_url(
            "postgres://admin:p%40ss@db.example.com:5433/app?sslmode=verify-full",
        )
        .unwrap();
        assert_eq!(pg.dialect, DialectId::PostgreSql);
        assert_eq!(pg.host.as_deref(), Some("db.example.com"));
        assert_eq!(pg.port, Some(5433));
        assert_eq!(pg.database.as_deref(), Some("app"));
        assert_eq!(pg.username.as_deref(), Some("admin"));
        assert_eq!(pg.tls_mode, TlsMode::VerifyFull);
        assert_eq!(pw.unwrap().expose(), "p@ss");
        assert!(pg.secret_key_id.is_none());

        let (my, _) =
            parse_connection_url("jdbc:mysql://localhost:3306/shop?ssl-mode=require").unwrap();
        assert_eq!(my.dialect, DialectId::MySql);
        assert_eq!(my.tls_mode, TlsMode::Require);
        assert_eq!(my.database.as_deref(), Some("shop"));

        let (sq, _) = parse_connection_url("jdbc:sqlite:/tmp/demo.db").unwrap();
        assert_eq!(sq.dialect, DialectId::Sqlite);
        assert_eq!(sq.file_path.as_deref(), Some("/tmp/demo.db"));

        let (mem, _) = parse_connection_url("sqlite::memory:").unwrap();
        assert_eq!(mem.file_path.as_deref(), Some(":memory:"));
    }
}
