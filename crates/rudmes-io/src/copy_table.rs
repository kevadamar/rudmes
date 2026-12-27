//! Cross-DataSource Streaming Table Copier (`P5-06`, `#![forbid(unsafe_code)]`).
//!
//! Translates batches of rows from any source dialect into dialect-aware
//! `CREATE TABLE` DDL + batched `INSERT` statements for any target dialect
//! (e.g. MySQL → PostgreSQL, SQLite → ClickHouse) without holding the full
//! dataset in memory.

#![forbid(unsafe_code)]

use crate::importer::{generate_create_table_ddl, infer_sql_type};
use rudmes_core::{ColumnMeta, DialectId, SqlValue, quote_ident};

/// Options controlling cross-data-source table copying.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyTableOptions {
    pub target_schema: Option<String>,
    pub target_table: String,
    pub target_dialect: DialectId,
    pub create_target_if_missing: bool,
    pub truncate_target_first: bool,
    pub batch_size: usize,
}

impl CopyTableOptions {
    #[must_use]
    pub fn new(target_table: impl Into<String>, target_dialect: DialectId) -> Self {
        Self {
            target_schema: None,
            target_table: target_table.into(),
            target_dialect,
            create_target_if_missing: true,
            truncate_target_first: false,
            batch_size: 250,
        }
    }
}

/// Summary report emitted after preparing or running a cross-DB copy job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyTableReport {
    pub target_table: String,
    pub rows_copied: usize,
    pub batches_emitted: usize,
    pub ddl_statements: Vec<String>,
}

fn qualify_target(opts: &CopyTableOptions) -> String {
    let tbl = quote_ident(opts.target_dialect, &opts.target_table);
    match opts.target_schema.as_deref().filter(|s| !s.is_empty()) {
        Some(schema) => format!("{}.{tbl}", quote_ident(opts.target_dialect, schema)),
        None => tbl,
    }
}

fn sql_literal(val: &SqlValue, dialect: DialectId) -> String {
    match val {
        SqlValue::Null => "NULL".to_string(),
        SqlValue::Bool(b) => match dialect {
            DialectId::Sqlite | DialectId::MsSql => if *b { "1" } else { "0" }.to_string(),
            _ => if *b { "TRUE" } else { "FALSE" }.to_string(),
        },
        SqlValue::I64(n) => n.to_string(),
        SqlValue::F64(x) => {
            if x.is_finite() {
                x.to_string()
            } else {
                "NULL".to_string()
            }
        }
        SqlValue::Decimal(d) => d.clone(),
        SqlValue::Bytes(bytes) => {
            let mut hex = String::with_capacity(bytes.len() * 2 + 4);
            hex.push_str("X'");
            for b in bytes {
                hex.push_str(&format!("{b:02X}"));
            }
            hex.push('\'');
            hex
        }
        other => {
            let escaped = other.to_display_string().replace('\'', "''");
            format!("'{escaped}'")
        }
    }
}

/// Generates optional `CREATE TABLE` and `TRUNCATE`/`DELETE` setup DDL before streaming batches.
#[must_use]
pub fn build_copy_setup_sql(
    columns: &[ColumnMeta],
    sample_rows: &[Vec<SqlValue>],
    opts: &CopyTableOptions,
) -> Vec<String> {
    let mut ddl = Vec::new();
    let target = qualify_target(opts);
    if opts.create_target_if_missing {
        let target_cols: Vec<ColumnMeta> = columns
            .iter()
            .enumerate()
            .map(|(idx, c)| {
                let mapped_type = if !c.data_type.trim().is_empty() && c.data_type != "unknown" {
                    translate_column_type(&c.data_type, opts.target_dialect)
                } else {
                    let samples: Vec<String> = sample_rows
                        .iter()
                        .filter_map(|r| r.get(idx))
                        .filter(|v| !v.is_null())
                        .map(SqlValue::to_display_string)
                        .collect();
                    let refs: Vec<&str> = samples.iter().map(String::as_str).collect();
                    infer_sql_type(&refs).to_string()
                };
                ColumnMeta::new(&c.name, mapped_type, c.nullable, c.primary_key, idx as u32)
            })
            .collect();
        let mut stmt =
            generate_create_table_ddl(opts.target_dialect, &opts.target_table, &target_cols);
        if let Some(schema) = opts.target_schema.as_deref().filter(|s| !s.is_empty()) {
            let raw_tbl = quote_ident(opts.target_dialect, &opts.target_table);
            stmt = stmt.replacen(
                &raw_tbl,
                &format!("{}.{raw_tbl}", quote_ident(opts.target_dialect, schema)),
                1,
            );
        }
        ddl.push(stmt);
    }
    if opts.truncate_target_first {
        if opts.target_dialect == DialectId::Sqlite {
            ddl.push(format!("DELETE FROM {target};"));
        } else {
            ddl.push(format!("TRUNCATE TABLE {target};"));
        }
    }
    ddl
}

/// Converts a single batch of source rows into one dialect-safe multi-row `INSERT` statement.
#[must_use]
pub fn build_copy_insert_batch(
    columns: &[ColumnMeta],
    batch: &[Vec<SqlValue>],
    opts: &CopyTableOptions,
) -> Option<String> {
    if columns.is_empty() || batch.is_empty() {
        return None;
    }
    let target = qualify_target(opts);
    let col_list: Vec<String> = columns
        .iter()
        .map(|c| quote_ident(opts.target_dialect, &c.name))
        .collect();
    let values_sql: Vec<String> = batch
        .iter()
        .map(|row| {
            let vals: Vec<String> = (0..columns.len())
                .map(|i| {
                    row.get(i).map_or_else(
                        || "NULL".to_string(),
                        |v| sql_literal(v, opts.target_dialect),
                    )
                })
                .collect();
            format!("({})", vals.join(", "))
        })
        .collect();
    Some(format!(
        "INSERT INTO {target} ({}) VALUES\n{};",
        col_list.join(", "),
        values_sql.join(",\n")
    ))
}

/// Streams `rows` in bounded `opts.batch_size` chunks through `emit_batch` without buffering all SQL.
pub fn stream_copy_table<F, E>(
    columns: &[ColumnMeta],
    rows: impl IntoIterator<Item = Vec<SqlValue>>,
    opts: &CopyTableOptions,
    mut emit_batch: F,
) -> Result<CopyTableReport, E>
where
    F: FnMut(String) -> Result<(), E>,
{
    let batch_size = opts.batch_size.max(1);
    let mut setup_sample = Vec::new();
    let mut buffer = Vec::with_capacity(batch_size);
    let mut setup_done = false;
    let mut ddl_statements = Vec::new();
    let mut rows_copied = 0usize;
    let mut batches_emitted = 0usize;

    for row in rows {
        if !setup_done && setup_sample.len() < 32 {
            setup_sample.push(row.clone());
        }
        buffer.push(row);
        if buffer.len() >= batch_size {
            if !setup_done {
                ddl_statements = build_copy_setup_sql(columns, &setup_sample, opts);
                for stmt in &ddl_statements {
                    emit_batch(stmt.clone())?;
                }
                setup_done = true;
            }
            if let Some(sql) = build_copy_insert_batch(columns, &buffer, opts) {
                emit_batch(sql)?;
                batches_emitted += 1;
                rows_copied += buffer.len();
            }
            buffer.clear();
        }
    }

    if !setup_done {
        ddl_statements = build_copy_setup_sql(columns, &setup_sample, opts);
        for stmt in &ddl_statements {
            emit_batch(stmt.clone())?;
        }
    }
    if !buffer.is_empty()
        && let Some(sql) = build_copy_insert_batch(columns, &buffer, opts)
    {
        emit_batch(sql)?;
        batches_emitted += 1;
        rows_copied += buffer.len();
    }

    Ok(CopyTableReport {
        target_table: opts.target_table.clone(),
        rows_copied,
        batches_emitted,
        ddl_statements,
    })
}

fn translate_column_type(src_type: &str, target: DialectId) -> String {
    let lower = src_type.trim().to_ascii_lowercase();
    if lower.contains("int") || lower.contains("serial") {
        match target {
            DialectId::PostgreSql => "BIGINT",
            DialectId::MySql | DialectId::MariaDb => "BIGINT",
            DialectId::MsSql => "BIGINT",
            DialectId::ClickHouse => "Int64",
            _ => "INTEGER",
        }
        .to_string()
    } else if lower.contains("bool") {
        match target {
            DialectId::Sqlite | DialectId::MsSql => "INTEGER",
            DialectId::ClickHouse => "UInt8",
            _ => "BOOLEAN",
        }
        .to_string()
    } else if lower.contains("float") || lower.contains("double") || lower.contains("real") {
        match target {
            DialectId::PostgreSql => "DOUBLE PRECISION",
            DialectId::ClickHouse => "Float64",
            _ => "DOUBLE",
        }
        .to_string()
    } else if lower.contains("blob") || lower.contains("bytea") || lower.contains("binary") {
        match target {
            DialectId::PostgreSql => "BYTEA",
            DialectId::MsSql => "VARBINARY(MAX)",
            DialectId::MySql | DialectId::MariaDb => "LONGBLOB",
            _ => "BLOB",
        }
        .to_string()
    } else {
        match target {
            DialectId::MsSql => "NVARCHAR(MAX)",
            DialectId::ClickHouse => "String",
            _ => "TEXT",
        }
        .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_cross_dialect_mysql_to_postgres() {
        let cols = vec![
            ColumnMeta::new("id", "int", false, true, 0),
            ColumnMeta::new("name", "varchar(100)", true, false, 1),
            ColumnMeta::new("active", "tinyint", false, false, 2),
        ];
        let rows = vec![
            vec![
                SqlValue::I64(1),
                SqlValue::Text("Ayu's".into()),
                SqlValue::Bool(true),
            ],
            vec![SqlValue::I64(2), SqlValue::Null, SqlValue::Bool(false)],
            vec![
                SqlValue::I64(3),
                SqlValue::Text("Budi".into()),
                SqlValue::Bool(true),
            ],
        ];
        let mut opts = CopyTableOptions::new("users", DialectId::PostgreSql);
        opts.target_schema = Some("analytics".into());
        opts.batch_size = 2;
        opts.truncate_target_first = true;

        let mut emitted = Vec::new();
        let report = stream_copy_table(&cols, rows, &opts, |sql| {
            emitted.push(sql);
            Ok::<(), ()>(())
        });
        assert_eq!(report.as_ref().map(|r| r.rows_copied), Ok(3));
        assert_eq!(report.as_ref().map(|r| r.batches_emitted), Ok(2));
        assert!(emitted[0].contains("CREATE TABLE"));
        assert!(emitted[0].contains("\"analytics\".\"users\""));
        assert!(emitted[1].contains("TRUNCATE TABLE \"analytics\".\"users\";"));
        assert!(emitted[2].contains("'Ayu''s'"));
        assert!(emitted[2].contains("TRUE"));
    }
}
