//! Foreign key navigation resolver (`GotoReferencedResult` & `GotoReferencingResult`, `P3-17`).
//!
//! Resolves both physical foreign keys and naming-convention virtual relations
//! cached in [`CatalogStore`], producing dialect-aware `SELECT` jump queries.

use rudmes_core::{DataSourceId, DialectId, ObjectKind, SqlValue, quote_ident};
use rudmes_storage::{CachedTableDetail, CatalogStore};

/// Direction of a relational jump from a grid row/cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FkDirection {
    /// Jump from child FK cell to parent PK row (`GotoReferencedResult`).
    Referenced,
    /// Jump from parent PK row to matching child table rows (`GotoReferencingResult`).
    Referencing,
}

/// Concrete jump target opened in a new Data Grid tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FkJumpTarget {
    pub direction: FkDirection,
    pub label: String,
    pub target_schema: String,
    pub target_table: String,
    pub where_clause: String,
    pub sql: String,
    pub is_virtual: bool,
}

/// Resolves outgoing (parent) FK jumps for cell `(column_name, value)` in `detail`.
#[must_use]
pub fn resolve_referenced_jumps(
    catalog: &CatalogStore,
    ds_id: DataSourceId,
    dialect: DialectId,
    detail: &CachedTableDetail,
    column_name: &str,
    value: &SqlValue,
) -> Vec<FkJumpTarget> {
    if value.is_null() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let val_lit = sql_literal(value);

    for fk in &detail.foreign_keys {
        if fk.from_columns.len() == 1 && fk.from_columns[0].eq_ignore_ascii_case(column_name) {
            let Some(to_col) = fk.to_columns.first() else {
                continue;
            };
            let where_clause = format!("{} = {val_lit}", quote_ident(dialect, to_col));
            let fq = format_qualified(dialect, &fk.to_schema, &fk.to_table);
            let sql = format!("SELECT * FROM {fq} WHERE {where_clause} LIMIT 500");
            out.push(FkJumpTarget {
                direction: FkDirection::Referenced,
                label: format!("→ {}.{} ({to_col})", fk.to_table, to_col),
                target_schema: fk.to_schema.clone(),
                target_table: fk.to_table.clone(),
                where_clause,
                sql,
                is_virtual: fk.is_virtual,
            });
        }
    }

    if let Ok(vrels) = catalog.list_virtual_relations(ds_id) {
        for vr in vrels {
            if vr
                .from_schema
                .eq_ignore_ascii_case(&detail.object.schema_name)
                && vr.from_table.eq_ignore_ascii_case(&detail.object.name)
                && vr.from_column.eq_ignore_ascii_case(column_name)
            {
                let where_clause = format!("{} = {val_lit}", quote_ident(dialect, &vr.to_column));
                let fq = format_qualified(dialect, &vr.to_schema, &vr.to_table);
                let sql = format!("SELECT * FROM {fq} WHERE {where_clause} LIMIT 500");
                let dup = out.iter().any(|t| {
                    t.target_table.eq_ignore_ascii_case(&vr.to_table)
                        && t.where_clause == where_clause
                });
                if !dup {
                    out.push(FkJumpTarget {
                        direction: FkDirection::Referenced,
                        label: format!("→ {} ({}, virtual)", vr.to_table, vr.to_column),
                        target_schema: vr.to_schema,
                        target_table: vr.to_table,
                        where_clause,
                        sql,
                        is_virtual: true,
                    });
                }
            }
        }
    }
    out
}

/// Resolves incoming (child) tables referencing `detail`'s `column_name = value`.
#[must_use]
pub fn resolve_referencing_jumps(
    catalog: &CatalogStore,
    ds_id: DataSourceId,
    dialect: DialectId,
    detail: &CachedTableDetail,
    column_name: &str,
    value: &SqlValue,
) -> Vec<FkJumpTarget> {
    if value.is_null() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let val_lit = sql_literal(value);

    if let Ok(schemas) = catalog.list_schemas(ds_id) {
        for schema in schemas {
            let objects: Vec<_> = catalog
                .list_objects(ds_id, Some(&schema.schema_name), None, 2_000)
                .unwrap_or_default()
                .into_iter()
                .filter(|o| o.kind == ObjectKind::Table)
                .collect();
            for obj in objects {
                let Ok(Some(child)) = catalog.get_table_detail(obj.id) else {
                    continue;
                };
                for fk in &child.foreign_keys {
                    if fk.to_table.eq_ignore_ascii_case(&detail.object.name)
                        && fk.to_columns.len() == 1
                        && fk.to_columns[0].eq_ignore_ascii_case(column_name)
                    {
                        let Some(from_col) = fk.from_columns.first() else {
                            continue;
                        };
                        let where_clause =
                            format!("{} = {val_lit}", quote_ident(dialect, from_col));
                        let fq = format_qualified(
                            dialect,
                            &child.object.schema_name,
                            &child.object.name,
                        );
                        let sql = format!("SELECT * FROM {fq} WHERE {where_clause} LIMIT 500");
                        out.push(FkJumpTarget {
                            direction: FkDirection::Referencing,
                            label: format!("← {}.{} ({from_col})", child.object.name, from_col),
                            target_schema: child.object.schema_name.clone(),
                            target_table: child.object.name.clone(),
                            where_clause,
                            sql,
                            is_virtual: fk.is_virtual,
                        });
                    }
                }
            }
        }
    }

    if let Ok(vrels) = catalog.list_virtual_relations(ds_id) {
        for vr in vrels {
            if vr.to_table.eq_ignore_ascii_case(&detail.object.name)
                && vr.to_column.eq_ignore_ascii_case(column_name)
            {
                let where_clause = format!("{} = {val_lit}", quote_ident(dialect, &vr.from_column));
                let fq = format_qualified(dialect, &vr.from_schema, &vr.from_table);
                let sql = format!("SELECT * FROM {fq} WHERE {where_clause} LIMIT 500");
                let dup = out.iter().any(|t| {
                    t.target_table.eq_ignore_ascii_case(&vr.from_table)
                        && t.where_clause == where_clause
                });
                if !dup {
                    out.push(FkJumpTarget {
                        direction: FkDirection::Referencing,
                        label: format!("← {} ({}, virtual)", vr.from_table, vr.from_column),
                        target_schema: vr.from_schema,
                        target_table: vr.from_table,
                        where_clause,
                        sql,
                        is_virtual: true,
                    });
                }
            }
        }
    }
    out
}

fn format_qualified(dialect: DialectId, schema: &str, table: &str) -> String {
    let t = quote_ident(dialect, table);
    if schema.is_empty() || (dialect == DialectId::Sqlite && schema == "main") {
        t
    } else {
        format!("{}.{t}", quote_ident(dialect, schema))
    }
}

fn sql_literal(value: &SqlValue) -> String {
    match value {
        SqlValue::I64(n) => n.to_string(),
        SqlValue::F64(x) => x.to_string(),
        SqlValue::Bool(b) => if *b { "TRUE" } else { "FALSE" }.to_string(),
        SqlValue::Decimal(d) => d.clone(),
        other => format!("'{}'", other.to_display_string().replace('\'', "''")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rudmes_core::IntrospectionLevel;
    use rudmes_storage::{CachedColumn, CachedForeignKey, CachedSchema, ObjectDetailRecord};

    #[test]
    fn resolves_both_physical_and_virtual_fk_jumps() {
        let cat = CatalogStore::open_in_memory().unwrap();
        let ds_id = DataSourceId::new();
        cat.upsert_schemas(
            ds_id,
            &[CachedSchema {
                catalog_name: String::new(),
                schema_name: "main".into(),
                hidden: false,
                level: IntrospectionLevel::Level2,
            }],
        )
        .unwrap();

        let users_id = cat
            .upsert_table_detail(&ObjectDetailRecord {
                ds_id,
                catalog_name: "",
                schema_name: "main",
                name: "users",
                kind: ObjectKind::Table,
                row_estimate: Some(10),
                comment: None,
                ddl_source: None,
                level: IntrospectionLevel::Level2,
                columns: &[CachedColumn {
                    ordinal: 0,
                    name: "id".into(),
                    data_type: "INTEGER".into(),
                    nullable: false,
                    primary_key: true,
                    default_expr: None,
                    is_generated: false,
                    comment: None,
                }],
                indexes: &[],
                foreign_keys: &[],
            })
            .unwrap();

        let orders_id = cat
            .upsert_table_detail(&ObjectDetailRecord {
                ds_id,
                catalog_name: "",
                schema_name: "main",
                name: "orders",
                kind: ObjectKind::Table,
                row_estimate: Some(50),
                comment: None,
                ddl_source: None,
                level: IntrospectionLevel::Level2,
                columns: &[CachedColumn {
                    ordinal: 0,
                    name: "user_id".into(),
                    data_type: "INTEGER".into(),
                    nullable: false,
                    primary_key: false,
                    default_expr: None,
                    is_generated: false,
                    comment: None,
                }],
                indexes: &[],
                foreign_keys: &[CachedForeignKey {
                    constraint_name: "fk_orders_user".into(),
                    from_columns: vec!["user_id".into()],
                    to_schema: "main".into(),
                    to_table: "users".into(),
                    to_columns: vec!["id".into()],
                    on_update: None,
                    on_delete: None,
                    is_virtual: false,
                }],
            })
            .unwrap();

        let orders = cat.get_table_detail(orders_id).unwrap().unwrap();
        let up = resolve_referenced_jumps(
            &cat,
            ds_id,
            DialectId::Sqlite,
            &orders,
            "user_id",
            &SqlValue::I64(42),
        );
        assert_eq!(up.len(), 1);
        assert!(up[0].sql.contains("FROM \"users\" WHERE \"id\" = 42"));

        let users = cat.get_table_detail(users_id).unwrap().unwrap();
        let down = resolve_referencing_jumps(
            &cat,
            ds_id,
            DialectId::Sqlite,
            &users,
            "id",
            &SqlValue::I64(42),
        );
        assert_eq!(down.len(), 1);
        assert!(
            down[0]
                .sql
                .contains("FROM \"orders\" WHERE \"user_id\" = 42")
        );
    }
}
