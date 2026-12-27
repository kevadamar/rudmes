//! Structural Schema Diff & 2-Way Migration SQL Generator (`P5-11`, `P5-12`).

use rudmes_core::{DataSourceId, DialectId, ObjectKind, Result, quote_ident};
use rudmes_storage::{CachedTableDetail, CatalogStore};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Comparison classification for one schema object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiffStatus {
    Added,
    Removed,
    Modified,
    Identical,
}

/// One diff row comparing left vs right schema objects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaDiffEntry {
    pub object_name: String,
    pub object_kind: ObjectKind,
    pub status: DiffStatus,
    pub left_ddl: String,
    pub right_ddl: String,
    pub migrate_left_to_right: Vec<String>,
    pub migrate_right_to_left: Vec<String>,
}

/// Compares two schemas in `CatalogStore` and generates 2-way migration SQL.
pub fn diff_schemas(
    catalog: &CatalogStore,
    left_ds: DataSourceId,
    left_schema: &str,
    right_ds: DataSourceId,
    right_schema: &str,
    dialect: DialectId,
) -> Result<Vec<SchemaDiffEntry>> {
    let left_map = load_schema_map(catalog, left_ds, left_schema)?;
    let right_map = load_schema_map(catalog, right_ds, right_schema)?;

    let mut all_names = BTreeMap::new();
    for (name, det) in &left_map {
        all_names.insert(name.clone(), det.object.kind);
    }
    for (name, det) in &right_map {
        all_names.entry(name.clone()).or_insert(det.object.kind);
    }

    let mut entries = Vec::new();
    for (name, kind) in all_names {
        match (left_map.get(&name), right_map.get(&name)) {
            (Some(l), None) => {
                let l_ddl = synthesize_ddl(dialect, l);
                entries.push(SchemaDiffEntry {
                    object_name: name.clone(),
                    object_kind: kind,
                    status: DiffStatus::Added,
                    left_ddl: l_ddl.clone(),
                    right_ddl: String::new(),
                    migrate_left_to_right: vec![l_ddl],
                    migrate_right_to_left: vec![format!(
                        "DROP {} {};",
                        kind_kw(kind),
                        quote_ident(dialect, &name)
                    )],
                });
            }
            (None, Some(r)) => {
                let r_ddl = synthesize_ddl(dialect, r);
                entries.push(SchemaDiffEntry {
                    object_name: name.clone(),
                    object_kind: kind,
                    status: DiffStatus::Removed,
                    left_ddl: String::new(),
                    right_ddl: r_ddl.clone(),
                    migrate_left_to_right: vec![format!(
                        "DROP {} {};",
                        kind_kw(kind),
                        quote_ident(dialect, &name)
                    )],
                    migrate_right_to_left: vec![r_ddl],
                });
            }
            (Some(l), Some(r)) => {
                let l_ddl = synthesize_ddl(dialect, l);
                let r_ddl = synthesize_ddl(dialect, r);
                let l2r = diff_table_columns(dialect, &name, l, r);
                let r2l = diff_table_columns(dialect, &name, r, l);
                let status = if l2r.is_empty() && r2l.is_empty() && l_ddl == r_ddl {
                    DiffStatus::Identical
                } else {
                    DiffStatus::Modified
                };
                entries.push(SchemaDiffEntry {
                    object_name: name,
                    object_kind: kind,
                    status,
                    left_ddl: l_ddl,
                    right_ddl: r_ddl,
                    migrate_left_to_right: l2r,
                    migrate_right_to_left: r2l,
                });
            }
            (None, None) => {}
        }
    }
    Ok(entries)
}

/// Concatenates selected diff entries into a single executable migration script.
#[must_use]
pub fn build_migration_script(entries: &[SchemaDiffEntry], left_to_right: bool) -> String {
    let mut lines = Vec::new();
    for e in entries {
        let stmts = if left_to_right {
            &e.migrate_left_to_right
        } else {
            &e.migrate_right_to_left
        };
        if !stmts.is_empty() {
            lines.push(format!("-- {} ({:?})", e.object_name, e.status));
            lines.extend(stmts.iter().cloned());
        }
    }
    lines.join("\n")
}

fn load_schema_map(
    catalog: &CatalogStore,
    ds_id: DataSourceId,
    schema: &str,
) -> Result<BTreeMap<String, CachedTableDetail>> {
    let objs = catalog.list_objects(ds_id, Some(schema), None, 10_000)?;
    let mut map = BTreeMap::new();
    for obj in objs {
        if let Some(detail) = catalog.get_table_detail(obj.id)? {
            map.insert(detail.object.name.to_ascii_lowercase(), detail);
        }
    }
    Ok(map)
}

fn diff_table_columns(
    dialect: DialectId,
    table: &str,
    src: &CachedTableDetail,
    dst: &CachedTableDetail,
) -> Vec<String> {
    let qt = quote_ident(dialect, table);
    let mut stmts = Vec::new();
    for sc in &src.columns {
        match dst
            .columns
            .iter()
            .find(|dc| dc.name.eq_ignore_ascii_case(&sc.name))
        {
            None => {
                let null_kw = if sc.nullable { "" } else { " NOT NULL" };
                stmts.push(format!(
                    "ALTER TABLE {qt} ADD COLUMN {} {}{null_kw};",
                    quote_ident(dialect, &sc.name),
                    sc.data_type
                ));
            }
            Some(dc) if !dc.data_type.eq_ignore_ascii_case(&sc.data_type) => {
                stmts.push(format!(
                    "ALTER TABLE {qt} ALTER COLUMN {} TYPE {};",
                    quote_ident(dialect, &sc.name),
                    sc.data_type
                ));
            }
            _ => {}
        }
    }
    for dc in &dst.columns {
        if !src
            .columns
            .iter()
            .any(|sc| sc.name.eq_ignore_ascii_case(&dc.name))
        {
            stmts.push(format!(
                "ALTER TABLE {qt} DROP COLUMN {};",
                quote_ident(dialect, &dc.name)
            ));
        }
    }
    stmts
}

fn synthesize_ddl(dialect: DialectId, det: &CachedTableDetail) -> String {
    if let Some(src) = &det.object.ddl_source {
        return src.clone();
    }
    let cols: Vec<String> = det
        .columns
        .iter()
        .map(|c| {
            let mut s = format!("    {} {}", quote_ident(dialect, &c.name), c.data_type);
            if c.primary_key {
                s.push_str(" PRIMARY KEY");
            }
            if !c.nullable {
                s.push_str(" NOT NULL");
            }
            s
        })
        .collect();
    format!(
        "CREATE TABLE {} (\n{}\n);",
        quote_ident(dialect, &det.object.name),
        cols.join(",\n")
    )
}

fn kind_kw(kind: ObjectKind) -> &'static str {
    match kind {
        ObjectKind::View | ObjectKind::MaterializedView => "VIEW",
        ObjectKind::Function => "FUNCTION",
        ObjectKind::Procedure => "PROCEDURE",
        _ => "TABLE",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rudmes_core::IntrospectionLevel;
    use rudmes_storage::{CachedColumn, CachedSchema, ObjectDetailRecord};

    #[test]
    fn diffs_two_schemas_and_generates_two_way_migrations() {
        let cat = CatalogStore::open_in_memory().unwrap();
        let left = DataSourceId::new();
        let right = DataSourceId::new();
        for ds in [left, right] {
            cat.upsert_schemas(
                ds,
                &[CachedSchema {
                    catalog_name: String::new(),
                    schema_name: "public".into(),
                    hidden: false,
                    level: IntrospectionLevel::Level2,
                }],
            )
            .unwrap();
        }
        let c_id = CachedColumn {
            ordinal: 0,
            name: "id".into(),
            data_type: "INTEGER".into(),
            nullable: false,
            primary_key: true,
            default_expr: None,
            is_generated: false,
            comment: None,
        };
        let c_email = CachedColumn {
            ordinal: 1,
            name: "email".into(),
            data_type: "TEXT".into(),
            nullable: true,
            primary_key: false,
            default_expr: None,
            is_generated: false,
            comment: None,
        };
        cat.upsert_table_detail(&ObjectDetailRecord {
            ds_id: left,
            catalog_name: "",
            schema_name: "public",
            name: "users",
            kind: ObjectKind::Table,
            row_estimate: None,
            comment: None,
            ddl_source: None,
            level: IntrospectionLevel::Level2,
            columns: &[c_id.clone(), c_email],
            indexes: &[],
            foreign_keys: &[],
        })
        .unwrap();
        cat.upsert_table_detail(&ObjectDetailRecord {
            ds_id: right,
            catalog_name: "",
            schema_name: "public",
            name: "users",
            kind: ObjectKind::Table,
            row_estimate: None,
            comment: None,
            ddl_source: None,
            level: IntrospectionLevel::Level2,
            columns: &[c_id],
            indexes: &[],
            foreign_keys: &[],
        })
        .unwrap();

        let entries =
            diff_schemas(&cat, left, "public", right, "public", DialectId::PostgreSql).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].status, DiffStatus::Modified);
        let l2r = build_migration_script(&entries, true);
        assert!(l2r.contains("ADD COLUMN \"email\" TEXT"));
        let r2l = build_migration_script(&entries, false);
        assert!(r2l.contains("DROP COLUMN \"email\""));
    }
}
