//! DDL Data Source Loader (`P5-14`).
//!
//! Scans a local directory of `.sql` migration/schema files and imports parsed
//! `CREATE TABLE` / `CREATE VIEW` definitions straight into `CatalogStore` as a
//! virtual data source (browsable, diffable against live DB, and autocomplete-ready!).

use rudmes_core::{AppError, DataSourceId, IntrospectionLevel, ObjectKind, Result};
use rudmes_storage::{CachedColumn, CachedSchema, CatalogStore, ObjectDetailRecord};
use std::path::Path;

/// Parses `.sql` files inside `dir` and registers virtual objects in `catalog`.
pub fn load_ddl_folder_into_catalog(
    dir: &Path,
    catalog: &CatalogStore,
    ds_id: DataSourceId,
    schema_name: &str,
) -> Result<usize> {
    catalog.upsert_schemas(
        ds_id,
        &[CachedSchema {
            catalog_name: String::new(),
            schema_name: schema_name.to_string(),
            hidden: false,
            level: IntrospectionLevel::Level3,
        }],
    )?;

    let mut count = 0usize;
    let rd = std::fs::read_dir(dir)
        .map_err(|e| AppError::storage(format!("read DDL dir {}: {e}", dir.display())))?;
    for entry in rd.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("sql") {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        for stmt in content.split(';') {
            let trimmed = stmt.trim();
            if let Some((kind, name, cols)) = parse_create_object(trimmed) {
                let ddl = format!("{trimmed};");
                catalog.upsert_table_detail(&ObjectDetailRecord {
                    ds_id,
                    catalog_name: "",
                    schema_name,
                    name: &name,
                    kind,
                    row_estimate: None,
                    comment: None,
                    ddl_source: Some(&ddl),
                    level: IntrospectionLevel::Level3,
                    columns: &cols,
                    indexes: &[],
                    foreign_keys: &[],
                })?;
                count += 1;
            }
        }
    }
    Ok(count)
}

fn parse_create_object(stmt: &str) -> Option<(ObjectKind, String, Vec<CachedColumn>)> {
    let upper = stmt.to_ascii_uppercase();
    let rest = upper.strip_prefix("CREATE ")?;
    let (kind, skip_len) = if rest.starts_with("TABLE ") {
        (ObjectKind::Table, "CREATE TABLE ".len())
    } else if rest.starts_with("VIEW ") {
        (ObjectKind::View, "CREATE VIEW ".len())
    } else {
        return None;
    };
    let after = stmt[skip_len..].trim_start();
    let after = after
        .strip_prefix("IF NOT EXISTS ")
        .or_else(|| after.strip_prefix("if not exists "))
        .unwrap_or(after);
    let raw_name = after
        .split(['(', ' ', '\n', '\t'])
        .next()?
        .trim_matches(|c| matches!(c, '"' | '`' | '[' | ']'));
    let table_name = raw_name.rsplit('.').next()?.to_string();
    if table_name.is_empty() {
        return None;
    }
    let mut cols = Vec::new();
    if kind == ObjectKind::Table
        && let (Some(open), Some(close)) = (stmt.find('('), stmt.rfind(')'))
        && close > open
    {
        for (ord, line) in stmt[open + 1..close].split(',').enumerate() {
            let l = line.trim();
            let lu = l.to_ascii_uppercase();
            if l.is_empty()
                || lu.starts_with("PRIMARY KEY")
                || lu.starts_with("FOREIGN KEY")
                || lu.starts_with("CONSTRAINT ")
                || lu.starts_with("UNIQUE ")
                || lu.starts_with("CHECK ")
            {
                continue;
            }
            let mut parts = l.split_whitespace();
            if let (Some(cname), Some(ctype)) = (parts.next(), parts.next()) {
                cols.push(CachedColumn {
                    ordinal: ord as u32,
                    name: cname
                        .trim_matches(|c| matches!(c, '"' | '`' | '[' | ']'))
                        .to_string(),
                    data_type: ctype.to_string(),
                    nullable: !lu.contains("NOT NULL"),
                    primary_key: lu.contains("PRIMARY KEY"),
                    default_expr: None,
                    is_generated: false,
                    comment: None,
                });
            }
        }
    }
    Some((kind, table_name, cols))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_sql_ddl_folder_into_virtual_catalog() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("001_init.sql"),
            "CREATE TABLE accounts (id BIGINT PRIMARY KEY, email TEXT NOT NULL);\nCREATE VIEW active_accounts AS SELECT * FROM accounts;",
        )
        .unwrap();
        let cat = CatalogStore::open_in_memory().unwrap();
        let ds_id = DataSourceId::new();
        let n = load_ddl_folder_into_catalog(dir.path(), &cat, ds_id, "ddl").unwrap();
        assert_eq!(n, 2);
        assert_eq!(cat.count_objects(ds_id).unwrap(), 2);
    }
}
