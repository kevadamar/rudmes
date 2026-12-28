//! Schema-aware autocomplete engine (< 10 ms) reading disk-backed `CatalogStore`
//! on demand with alias filtering and smart `JOIN ... ON` FK suggestions (`P4-02`).

use crate::scope::resolve_scope;
use rudmes_core::{DataSourceId, DialectId, ObjectKind};
use rudmes_storage::CatalogStore;
use serde::{Deserialize, Serialize};

/// Category of one completion proposal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompletionKind {
    Keyword,
    Function,
    Schema,
    Table,
    View,
    Column,
    JoinCondition,
    Template,
}

/// Single completion item returned to the SQL Console popup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletionItem {
    pub label: String,
    pub insert_text: String,
    pub kind: CompletionKind,
    pub detail: String,
    pub score: u32,
}

const DIALECT_KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "JOIN",
    "INNER JOIN",
    "LEFT JOIN",
    "RIGHT JOIN",
    "FULL JOIN",
    "CROSS JOIN",
    "ON",
    "USING",
    "GROUP BY",
    "ORDER BY",
    "HAVING",
    "LIMIT",
    "OFFSET",
    "DISTINCT",
    "UNION",
    "UNION ALL",
    "INTERSECT",
    "EXCEPT",
    "WITH",
    "AS",
    "CASE",
    "WHEN",
    "THEN",
    "ELSE",
    "END",
    "AND",
    "OR",
    "NOT",
    "IS NULL",
    "IS NOT NULL",
    "IN",
    "BETWEEN",
    "LIKE",
    "EXISTS",
    "INSERT INTO",
    "VALUES",
    "UPDATE",
    "SET",
    "DELETE FROM",
    "CREATE TABLE",
    "ALTER TABLE",
    "DROP TABLE",
    "CREATE INDEX",
    "EXPLAIN",
    "EXPLAIN ANALYZE",
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
];

const BUILTIN_FUNCTIONS: &[(&str, &str)] = &[
    ("COUNT(*)", "Aggregate row count"),
    ("SUM(expr)", "Numeric sum"),
    ("AVG(expr)", "Arithmetic mean"),
    ("MIN(expr)", "Minimum value"),
    ("MAX(expr)", "Maximum value"),
    ("COALESCE(a, b)", "First non-NULL expression"),
    ("NULLIF(a, b)", "NULL if a = b"),
    ("LOWER(text)", "Lowercase string"),
    ("UPPER(text)", "Uppercase string"),
    ("LENGTH(text)", "String length"),
    ("SUBSTRING(text, start, len)", "Extract substring"),
    ("TRIM(text)", "Strip leading/trailing spaces"),
    ("ROUND(num, scale)", "Round numeric value"),
    ("ABS(num)", "Absolute value"),
    ("NOW()", "Current timestamp"),
    ("CURRENT_TIMESTAMP", "Standard current timestamp"),
    ("CAST(expr AS type)", "Explicit type conversion"),
    (
        "ROW_NUMBER() OVER ()",
        "Sequential row number window function",
    ),
];

/// Computes schema-aware completion candidates at `cursor_offset` (< 10 ms via SQLite index).
#[must_use]
pub fn complete_sql(
    sql: &str,
    cursor_offset: usize,
    _dialect: DialectId,
    catalog: Option<&CatalogStore>,
    ds_id: Option<DataSourceId>,
) -> Vec<CompletionItem> {
    let mut clamped = cursor_offset.min(sql.len());
    while clamped > 0 && !sql.is_char_boundary(clamped) {
        clamped -= 1;
    }
    let before = &sql[..clamped];
    let prefix = extract_word_prefix(before);
    let prefix_lower = prefix.to_ascii_lowercase();
    let scope = resolve_scope(sql);
    let mut items = Vec::new();

    // Case 1: Qualified `alias.` completion → ONLY columns of that alias/table!
    if let Some(qualifier) = trailing_qualifier(before, &prefix)
        && let (Some(cat), Some(id)) = (catalog, ds_id)
    {
        if let Some(binding) = scope.resolve_alias(&qualifier) {
            for col in lookup_table_columns(cat, id, binding.schema.as_deref(), &binding.table) {
                if col.name.to_ascii_lowercase().starts_with(&prefix_lower) {
                    items.push(CompletionItem {
                        label: col.name.clone(),
                        insert_text: col.name,
                        kind: CompletionKind::Column,
                        detail: format!(
                            "{}.{} • {}",
                            binding.table,
                            col.data_type,
                            if col.primary_key { "PK" } else { "col" }
                        ),
                        score: 100,
                    });
                }
            }
            return items;
        }
        // Also check `schema.` → tables/views in that schema.
        if let Ok(objs) = cat.list_objects(id, Some(&qualifier), None, 200) {
            for obj in objs {
                if obj.name.to_ascii_lowercase().starts_with(&prefix_lower) {
                    items.push(CompletionItem {
                        label: obj.name.clone(),
                        insert_text: obj.name,
                        kind: if obj.kind == ObjectKind::View {
                            CompletionKind::View
                        } else {
                            CompletionKind::Table
                        },
                        detail: format!("{qualifier} • {:?}", obj.kind),
                        score: 95,
                    });
                }
            }
            if !items.is_empty() {
                return items;
            }
        }
    }
    // Case 2: Smart `JOIN ... ON` FK suggestions when `ON` immediately precedes cursor.
    let upper_tail = before.trim_end().to_ascii_uppercase();
    if upper_tail.ends_with(" ON")
        && let (Some(cat), Some(id)) = (catalog, ds_id)
    {
        for join_sql in build_fk_join_suggestions(cat, id, &scope.bindings) {
            items.push(CompletionItem {
                label: join_sql.clone(),
                insert_text: join_sql,
                kind: CompletionKind::JoinCondition,
                detail: "Foreign key join condition".to_string(),
                score: 120,
            });
        }
    }

    // Case 3: Columns from all tables currently in scope.
    if let (Some(cat), Some(id)) = (catalog, ds_id) {
        for b in &scope.bindings {
            if b.is_cte {
                continue;
            }
            for col in lookup_table_columns(cat, id, b.schema.as_deref(), &b.table) {
                if prefix_lower.is_empty()
                    || col.name.to_ascii_lowercase().starts_with(&prefix_lower)
                {
                    items.push(CompletionItem {
                        label: col.name.clone(),
                        insert_text: col.name,
                        kind: CompletionKind::Column,
                        detail: format!("{} ({})", b.table, col.data_type),
                        score: 85,
                    });
                }
            }
        }

        // Visible schemas matching prefix (covering index — skips thousands of hidden schemas).
        if let Ok(schemas) = cat.list_visible_schemas(id, Some(120)) {
            for s in schemas {
                if prefix_lower.is_empty()
                    || s.schema_name
                        .to_ascii_lowercase()
                        .starts_with(&prefix_lower)
                {
                    items.push(CompletionItem {
                        label: s.schema_name.clone(),
                        insert_text: s.schema_name,
                        kind: CompletionKind::Schema,
                        detail: "Schema".to_string(),
                        score: 65,
                    });
                }
            }
        }
        // Use FTS5 inverted index when searching by prefix (< 2 ms even on 1M+ cached objects)
        // instead of a full-table `LIKE '%...%'` scan on `db_objects`.
        if !prefix_lower.is_empty() {
            if let Ok(hits) = cat.search_objects(&prefix_lower, Some(id), 60) {
                for hit in hits {
                    items.push(CompletionItem {
                        label: hit.object_name.clone(),
                        insert_text: hit.object_name,
                        kind: if hit.kind == ObjectKind::View {
                            CompletionKind::View
                        } else {
                            CompletionKind::Table
                        },
                        detail: format!("{}.{:?}", hit.schema_name, hit.kind),
                        score: 75,
                    });
                }
            }
        } else if let Ok(objs) = cat.list_objects(id, None, None, 40) {
            for obj in objs {
                items.push(CompletionItem {
                    label: obj.name.clone(),
                    insert_text: obj.name,
                    kind: if obj.kind == ObjectKind::View {
                        CompletionKind::View
                    } else {
                        CompletionKind::Table
                    },
                    detail: format!("{}.{:?}", obj.schema_name, obj.kind),
                    score: 75,
                });
            }
        }
    }

    // Keywords & functions.
    for kw in DIALECT_KEYWORDS {
        if prefix_lower.is_empty() || kw.to_ascii_lowercase().starts_with(&prefix_lower) {
            items.push(CompletionItem {
                label: (*kw).to_string(),
                insert_text: (*kw).to_string(),
                kind: CompletionKind::Keyword,
                detail: "Keyword".to_string(),
                score: 50,
            });
        }
    }
    for (sig, desc) in BUILTIN_FUNCTIONS {
        if prefix_lower.is_empty() || sig.to_ascii_lowercase().starts_with(&prefix_lower) {
            items.push(CompletionItem {
                label: (*sig).to_string(),
                insert_text: (*sig).to_string(),
                kind: CompletionKind::Function,
                detail: (*desc).to_string(),
                score: 55,
            });
        }
    }

    items.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.label.cmp(&b.label)));
    items.truncate(120);
    items
}

fn lookup_table_columns(
    cat: &CatalogStore,
    ds_id: DataSourceId,
    schema: Option<&str>,
    table: &str,
) -> Vec<rudmes_storage::CachedColumn> {
    let Ok(objs) = cat.list_objects(ds_id, schema, Some(table), 20) else {
        return Vec::new();
    };
    let Some(obj) = objs
        .into_iter()
        .find(|o| o.name.eq_ignore_ascii_case(table))
    else {
        return Vec::new();
    };
    cat.get_table_detail(obj.id)
        .ok()
        .flatten()
        .map(|d| d.columns)
        .unwrap_or_default()
}

fn build_fk_join_suggestions(
    cat: &CatalogStore,
    ds_id: DataSourceId,
    bindings: &[crate::scope::TableBinding],
) -> Vec<String> {
    let mut out = Vec::new();
    for b in bindings {
        let Ok(objs) = cat.list_objects(ds_id, b.schema.as_deref(), Some(&b.table), 10) else {
            continue;
        };
        let Some(obj) = objs
            .into_iter()
            .find(|o| o.name.eq_ignore_ascii_case(&b.table))
        else {
            continue;
        };
        let Ok(Some(detail)) = cat.get_table_detail(obj.id) else {
            continue;
        };
        let from_ref = b.alias.as_deref().unwrap_or(&b.table);
        for fk in &detail.foreign_keys {
            if let (Some(fc), Some(tc)) = (fk.from_columns.first(), fk.to_columns.first())
                && let Some(target) = bindings
                    .iter()
                    .find(|t| t.table.eq_ignore_ascii_case(&fk.to_table))
            {
                let to_ref = target.alias.as_deref().unwrap_or(&target.table);
                out.push(format!("{from_ref}.{fc} = {to_ref}.{tc}"));
            }
        }
    }
    if let Ok(vrels) = cat.list_virtual_relations(ds_id) {
        for vr in vrels {
            if let (Some(fb), Some(tb)) = (
                bindings
                    .iter()
                    .find(|b| b.table.eq_ignore_ascii_case(&vr.from_table)),
                bindings
                    .iter()
                    .find(|b| b.table.eq_ignore_ascii_case(&vr.to_table)),
            ) {
                let expr = format!(
                    "{}.{} = {}.{}",
                    fb.alias.as_deref().unwrap_or(&fb.table),
                    vr.from_column,
                    tb.alias.as_deref().unwrap_or(&tb.table),
                    vr.to_column
                );
                if !out.contains(&expr) {
                    out.push(expr);
                }
            }
        }
    }
    out
}

fn extract_word_prefix(before: &str) -> String {
    let rev: String = before
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    rev.chars().rev().collect()
}

fn trailing_qualifier(before: &str, prefix: &str) -> Option<String> {
    let without_prefix = before.strip_suffix(prefix)?;
    let before_dot = without_prefix.strip_suffix('.')?;
    let q = extract_word_prefix(before_dot);
    (!q.is_empty()).then_some(q)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rudmes_core::IntrospectionLevel;
    use rudmes_storage::{CachedColumn, CachedForeignKey, CachedSchema, ObjectDetailRecord};

    #[test]
    fn suggests_alias_columns_and_smart_fk_join_conditions() {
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
        cat.upsert_table_detail(&ObjectDetailRecord {
            ds_id,
            catalog_name: "",
            schema_name: "main",
            name: "users",
            kind: ObjectKind::Table,
            row_estimate: None,
            comment: None,
            ddl_source: None,
            level: IntrospectionLevel::Level2,
            columns: &[
                CachedColumn {
                    ordinal: 0,
                    name: "id".into(),
                    data_type: "INT".into(),
                    nullable: false,
                    primary_key: true,
                    default_expr: None,
                    is_generated: false,
                    comment: None,
                },
                CachedColumn {
                    ordinal: 1,
                    name: "email".into(),
                    data_type: "TEXT".into(),
                    nullable: false,
                    primary_key: false,
                    default_expr: None,
                    is_generated: false,
                    comment: None,
                },
            ],
            indexes: &[],
            foreign_keys: &[],
        })
        .unwrap();
        cat.upsert_table_detail(&ObjectDetailRecord {
            ds_id,
            catalog_name: "",
            schema_name: "main",
            name: "orders",
            kind: ObjectKind::Table,
            row_estimate: None,
            comment: None,
            ddl_source: None,
            level: IntrospectionLevel::Level2,
            columns: &[CachedColumn {
                ordinal: 0,
                name: "user_id".into(),
                data_type: "INT".into(),
                nullable: false,
                primary_key: false,
                default_expr: None,
                is_generated: false,
                comment: None,
            }],
            indexes: &[],
            foreign_keys: &[CachedForeignKey {
                constraint_name: "fk_user".into(),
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

        let alias_sql = "SELECT u.em FROM users u";
        let items = complete_sql(alias_sql, 11, DialectId::Sqlite, Some(&cat), Some(ds_id));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label, "email");

        let join_sql = "SELECT * FROM users u JOIN orders o ON ";
        let join_items = complete_sql(
            join_sql,
            join_sql.len(),
            DialectId::Sqlite,
            Some(&cat),
            Some(ds_id),
        );
        assert!(
            join_items
                .iter()
                .any(|i| i.kind == CompletionKind::JoinCondition && i.label == "o.user_id = u.id")
        );
    }

    #[test]
    fn complete_sql_handles_multibyte_utf8_cursor() {
        let sql = "SELECT 'héllo 🚀', sel";
        for offset in 0..=sql.len() + 4 {
            let _ = complete_sql(sql, offset, DialectId::PostgreSql, None, None);
        }
    }
}
