//! Universal database driver traits, connection manager, transaction-safe
//! state machine, URL/JDBC parser, Read-Only guard, and conformance suite.

#![forbid(unsafe_code)]

pub mod conformance;
pub mod manager;
pub mod readonly;
pub mod state;
pub mod tier2;
pub mod traits;
pub mod url;

pub use conformance::run_driver_conformance;
pub use manager::{
    CliDumpEndpoint, ConnectionManager, EphemeralSession, ManagedSession, SessionId,
    SessionSnapshot,
};
pub use readonly::is_mutating_sql;
pub use state::{SessionState, SessionStateMachine};
pub use tier2::{
    RedisNamespaceNode, build_redis_key_tree, clickhouse_list_tables_sql, duckdb_cross_ds_join_sql,
    duckdb_direct_file_sql, mssql_list_tables_sql,
};
pub use traits::{
    CancelHandle, CatalogIntrospector, ConnectContext, DatabaseDriver, DdlGenerator,
    DiagnosticsReport, DriverRegistry, ExplainNode, ExplainProvider, ObjectSummary, QueryBatch,
    QueryResult, SchemaInfo, SessionHandle, TableDetailInfo, TypeSystem,
};
pub use url::parse_connection_url;
