//! Lightweight Tier-2 engine SQL helpers & DuckDB Federation planner
//! (`P6-01`–`P6-06`, `P6-14`) kept zero-dependency so default binary stays `< 45 MB`.

use std::collections::BTreeMap;

/// Builds a DuckDB zero-import query directly over local `.parquet`, `.csv`, or `.json` (`P6-01`).
#[must_use]
pub fn duckdb_direct_file_sql(path: &str, limit: usize) -> String {
    let esc = path.replace('\'', "''");
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".parquet") {
        format!("SELECT * FROM read_parquet('{esc}') LIMIT {limit};")
    } else if lower.ends_with(".json") || lower.ends_with(".jsonl") || lower.ends_with(".ndjson") {
        format!("SELECT * FROM read_json_auto('{esc}') LIMIT {limit};")
    } else {
        format!("SELECT * FROM read_csv_auto('{esc}') LIMIT {limit};")
    }
}

/// Builds a DuckDB cross-data-source federation join SQL (`P6-14`).
#[must_use]
pub fn duckdb_cross_ds_join_sql(
    left_alias: &str,
    left_table: &str,
    left_key: &str,
    right_alias: &str,
    right_table: &str,
    right_key: &str,
    limit: usize,
) -> String {
    format!(
        "SELECT *\nFROM {left_alias}.{left_table} l\nJOIN {right_alias}.{right_table} r\n  ON l.{left_key} = r.{right_key}\nLIMIT {limit};"
    )
}

/// Hierarchical Redis key namespace node built by splitting keys on `:` (`P6-04`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RedisNamespaceNode {
    pub children: BTreeMap<String, RedisNamespaceNode>,
    pub leaf_key: Option<String>,
}

/// Organizes flat Redis keys (e.g. `user:42:profile`) into a browsable namespace tree.
#[must_use]
pub fn build_redis_key_tree(keys: &[String], separator: char) -> RedisNamespaceNode {
    let mut root = RedisNamespaceNode::default();
    for key in keys {
        let mut cur = &mut root;
        for part in key.split(separator) {
            cur = cur.children.entry(part.to_string()).or_default();
        }
        cur.leaf_key = Some(key.clone());
    }
    root
}

/// Returns ClickHouse `system.tables` introspection SQL (`P6-05`).
#[must_use]
pub fn clickhouse_list_tables_sql(database: &str) -> String {
    let esc = database.replace('\'', "''");
    format!(
        "SELECT name, engine, total_rows FROM system.tables WHERE database = '{esc}' ORDER BY name;"
    )
}

/// Returns MSSQL `sys.tables` introspection SQL (`P6-02`).
#[must_use]
pub fn mssql_list_tables_sql() -> &'static str {
    "SELECT s.name AS schema_name, t.name AS table_name FROM sys.tables t JOIN sys.schemas s ON s.schema_id = t.schema_id ORDER BY s.name, t.name;"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_duckdb_direct_and_redis_tree() {
        assert!(duckdb_direct_file_sql("/tmp/events.parquet", 100).contains("read_parquet"));
        let tree = build_redis_key_tree(
            &[
                "user:1:name".into(),
                "user:1:email".into(),
                "cache:home".into(),
            ],
            ':',
        );
        assert!(tree.children.contains_key("user"));
        assert!(tree.children.contains_key("cache"));
        assert_eq!(tree.children["user"].children["1"].children.len(), 2);
    }
}
