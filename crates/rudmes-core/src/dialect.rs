//! SQL/NoSQL dialect identifiers and dialect-level metadata.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Supported database dialect families.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DialectId {
    PostgreSql,
    CockroachDb,
    Redshift,
    Greenplum,
    YugabyteDb,
    MySql,
    MariaDb,
    TiDb,
    SingleStore,
    Sqlite,
    DuckDb,
    MsSql,
    Oracle,
    ClickHouse,
    Snowflake,
    BigQuery,
    Trino,
    MongoDb,
    Redis,
    Cassandra,
    GenericSql,
}

impl DialectId {
    /// Human-readable label shown in the UI.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::PostgreSql => "PostgreSQL",
            Self::CockroachDb => "CockroachDB",
            Self::Redshift => "Amazon Redshift",
            Self::Greenplum => "Greenplum",
            Self::YugabyteDb => "YugabyteDB",
            Self::MySql => "MySQL",
            Self::MariaDb => "MariaDB",
            Self::TiDb => "TiDB",
            Self::SingleStore => "SingleStore",
            Self::Sqlite => "SQLite",
            Self::DuckDb => "DuckDB",
            Self::MsSql => "SQL Server",
            Self::Oracle => "Oracle",
            Self::ClickHouse => "ClickHouse",
            Self::Snowflake => "Snowflake",
            Self::BigQuery => "BigQuery",
            Self::Trino => "Trino",
            Self::MongoDb => "MongoDB",
            Self::Redis => "Redis",
            Self::Cassandra => "Cassandra",
            Self::GenericSql => "Generic SQL",
        }
    }

    /// Default TCP port for network-based engines, or `None` for embedded engines.
    #[must_use]
    pub const fn default_port(self) -> Option<u16> {
        match self {
            Self::PostgreSql | Self::Greenplum => Some(5432),
            Self::CockroachDb => Some(26257),
            Self::Redshift => Some(5439),
            Self::YugabyteDb => Some(5433),
            Self::MySql | Self::MariaDb | Self::SingleStore => Some(3306),
            Self::TiDb => Some(4000),
            Self::Sqlite | Self::DuckDb | Self::GenericSql => None,
            Self::MsSql => Some(1433),
            Self::Oracle => Some(1521),
            Self::ClickHouse => Some(8123),
            Self::Snowflake | Self::BigQuery => Some(443),
            Self::Trino => Some(8080),
            Self::MongoDb => Some(27017),
            Self::Redis => Some(6379),
            Self::Cassandra => Some(9042),
        }
    }

    /// Identifier delimiter pair `(open, close)` used by `quote_ident`.
    #[must_use]
    pub const fn identifier_quote(self) -> (char, char) {
        match self {
            Self::MySql | Self::MariaDb | Self::TiDb | Self::SingleStore | Self::BigQuery => {
                ('`', '`')
            }
            Self::MsSql => ('[', ']'),
            _ => ('"', '"'),
        }
    }

    /// Whether the engine is relational SQL (as opposed to document/KV).
    #[must_use]
    pub const fn is_relational(self) -> bool {
        !matches!(self, Self::MongoDb | Self::Redis)
    }

    /// Whether this dialect supports standard ACID manual transactions.
    #[must_use]
    pub const fn supports_transactions(self) -> bool {
        matches!(
            self,
            Self::PostgreSql
                | Self::CockroachDb
                | Self::Redshift
                | Self::Greenplum
                | Self::YugabyteDb
                | Self::MySql
                | Self::MariaDb
                | Self::TiDb
                | Self::SingleStore
                | Self::Sqlite
                | Self::DuckDb
                | Self::MsSql
                | Self::Oracle
        )
    }
}

impl fmt::Display for DialectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialect_defaults_and_quotes() {
        assert_eq!(DialectId::PostgreSql.default_port(), Some(5432));
        assert_eq!(DialectId::MySql.identifier_quote(), ('`', '`'));
        assert_eq!(DialectId::MsSql.identifier_quote(), ('[', ']'));
        assert_eq!(DialectId::Sqlite.default_port(), None);
        assert!(!DialectId::Redis.is_relational());
        assert!(DialectId::PostgreSql.supports_transactions());
    }
}
