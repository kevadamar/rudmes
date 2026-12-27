//! Full-Text Database Search SQL generator (`P6-13`), Stored Procedure call
//! builder (`P6-16`), and Server Monitor / Active Queries SQL (`P6-17`).

use rudmes_core::{DataSourceId, DialectId, ObjectKind, Result, quote_ident};
use rudmes_storage::CatalogStore;

/// One generated per-table search query for `DatabaseView.FullTextSearch`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableSearchTask {
    pub schema: String,
    pub table: String,
    pub matched_columns: Vec<String>,
    pub sql: String,
}

/// Builds safe batched `SELECT ... WHERE LOWER(col) LIKE '%needle%'` queries across
/// every text-like column in the cached catalog (`P6-13`).
pub fn plan_full_text_search(
    catalog: &CatalogStore,
    ds_id: DataSourceId,
    dialect: DialectId,
    schema_filter: Option<&str>,
    needle: &str,
    limit_per_table: usize,
) -> Result<Vec<TableSearchTask>> {
    let trimmed = needle.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let esc_like = trimmed.to_ascii_lowercase().replace('\'', "''");
    let objs = catalog.list_objects(ds_id, schema_filter, None, 2_000)?;
    let mut tasks = Vec::new();
    for obj in objs {
        if obj.kind != ObjectKind::Table {
            continue;
        }
        let Some(det) = catalog.get_table_detail(obj.id)? else {
            continue;
        };
        let text_cols: Vec<String> = det
            .columns
            .iter()
            .filter(|c| {
                let ty = c.data_type.to_ascii_lowercase();
                ty.contains("char")
                    || ty.contains("text")
                    || ty.contains("clob")
                    || ty.contains("json")
                    || ty.contains("uuid")
            })
            .map(|c| c.name.clone())
            .collect();
        if text_cols.is_empty() {
            continue;
        }
        let preds: Vec<String> = text_cols
            .iter()
            .map(|c| {
                format!(
                    "LOWER(CAST({} AS TEXT)) LIKE '%{esc_like}%'",
                    quote_ident(dialect, c)
                )
            })
            .collect();
        let fq = if det.object.schema_name.is_empty()
            || (dialect == DialectId::Sqlite && det.object.schema_name == "main")
        {
            quote_ident(dialect, &det.object.name)
        } else {
            format!(
                "{}.{}",
                quote_ident(dialect, &det.object.schema_name),
                quote_ident(dialect, &det.object.name)
            )
        };
        let sql = format!(
            "SELECT * FROM {fq} WHERE {} LIMIT {limit_per_table}",
            preds.join(" OR ")
        );
        tasks.push(TableSearchTask {
            schema: det.object.schema_name,
            table: det.object.name,
            matched_columns: text_cols,
            sql,
        });
    }
    Ok(tasks)
}

/// Generates a dialect-aware `CALL` / `EXEC` statement for `ExecuteRoutine` (`P6-16`).
#[must_use]
pub fn build_execute_routine_sql(
    dialect: DialectId,
    schema: Option<&str>,
    routine_name: &str,
    args: &[String],
) -> String {
    let fq = match schema.filter(|s| !s.is_empty()) {
        Some(s) => format!(
            "{}.{}",
            quote_ident(dialect, s),
            quote_ident(dialect, routine_name)
        ),
        None => quote_ident(dialect, routine_name),
    };
    let joined = args.join(", ");
    match dialect {
        DialectId::MsSql => format!("EXEC {fq} {joined};"),
        DialectId::PostgreSql => format!("CALL {fq}({joined});"),
        _ => format!("CALL {fq}({joined});"),
    }
}

/// Returns the native active-queries monitoring SQL for Server Monitor (`P6-17`).
#[must_use]
pub fn active_queries_sql(dialect: DialectId) -> Option<&'static str> {
    match dialect {
        DialectId::PostgreSql => Some(
            "SELECT pid, usename, state, query_start, query FROM pg_stat_activity WHERE state <> 'idle' ORDER BY query_start ASC;",
        ),
        DialectId::MySql | DialectId::MariaDb => Some("SHOW FULL PROCESSLIST;"),
        DialectId::MsSql => Some(
            "SELECT r.session_id, r.status, r.total_elapsed_time, t.text FROM sys.dm_exec_requests r CROSS APPLY sys.dm_exec_sql_text(r.sql_handle) t;",
        ),
        _ => None,
    }
}

/// Returns the native SQL to terminate a running server session/query (`P6-17`).
#[must_use]
pub fn terminate_query_sql(dialect: DialectId, session_id: u64) -> Option<String> {
    match dialect {
        DialectId::PostgreSql => Some(format!("SELECT pg_terminate_backend({session_id});")),
        DialectId::MySql | DialectId::MariaDb => Some(format!("KILL QUERY {session_id};")),
        DialectId::MsSql => Some(format!("KILL {session_id};")),
        _ => None,
    }
}
