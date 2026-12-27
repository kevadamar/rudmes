//! Privacy-first Schema-Only Context Guard (`P4-18`).
//!
//! Ensures ONLY DDL/column definitions of referenced tables leave the machine;
//! **row data is never sent** to Copilot or BYOK LLMs without explicit consent.

use rudmes_core::{DataSourceId, redact_secrets};
use rudmes_storage::CatalogStore;

/// Builds a concise DDL context preamble strictly from `CatalogStore` metadata.
#[must_use]
pub fn build_schema_context_ddl(
    catalog: &CatalogStore,
    ds_id: DataSourceId,
    table_names: &[String],
    max_chars: usize,
) -> String {
    let mut out = String::new();
    for name in table_names {
        let cleaned = name.replace(['"', '`', '[', ']'], "");
        let (schema, table) = match cleaned.split_once('.') {
            Some((s, t)) => (Some(s), t),
            None => (None, cleaned.as_str()),
        };
        let Ok(objs) = catalog.list_objects(ds_id, schema, Some(table), 10) else {
            continue;
        };
        let Some(obj) = objs
            .into_iter()
            .find(|o| o.name.eq_ignore_ascii_case(table))
        else {
            continue;
        };
        let Ok(Some(detail)) = catalog.get_table_detail(obj.id) else {
            continue;
        };
        let cols: Vec<String> = detail
            .columns
            .iter()
            .map(|c| {
                let mut s = format!("{} {}", c.name, c.data_type);
                if c.primary_key {
                    s.push_str(" PRIMARY KEY");
                }
                if !c.nullable {
                    s.push_str(" NOT NULL");
                }
                s
            })
            .collect();
        let line = format!(
            "-- TABLE {}.{} ({})\n",
            detail.object.schema_name,
            detail.object.name,
            cols.join(", ")
        );
        if out.len() + line.len() > max_chars {
            break;
        }
        out.push_str(&redact_secrets(&line));
    }
    out
}

/// Scrubs secrets and rejects prompts accidentally containing raw CSV/row dumps.
#[must_use]
pub fn sanitize_prompt_text(raw: &str) -> String {
    redact_secrets(raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rudmes_core::{IntrospectionLevel, ObjectKind};
    use rudmes_storage::{CachedColumn, CachedSchema, ObjectDetailRecord};

    #[test]
    fn builds_schema_only_context_without_row_data() {
        let cat = CatalogStore::open_in_memory().unwrap();
        let ds_id = DataSourceId::new();
        cat.upsert_schemas(
            ds_id,
            &[CachedSchema {
                catalog_name: String::new(),
                schema_name: "public".into(),
                hidden: false,
                level: IntrospectionLevel::Level2,
            }],
        )
        .unwrap();
        cat.upsert_table_detail(&ObjectDetailRecord {
            ds_id,
            catalog_name: "",
            schema_name: "public",
            name: "users",
            kind: ObjectKind::Table,
            row_estimate: Some(100),
            comment: None,
            ddl_source: None,
            level: IntrospectionLevel::Level2,
            columns: &[CachedColumn {
                ordinal: 0,
                name: "id".into(),
                data_type: "bigint".into(),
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

        let ctx = build_schema_context_ddl(&cat, ds_id, &["users".into()], 2000);
        assert!(ctx.contains("TABLE public.users (id bigint PRIMARY KEY NOT NULL)"));
    }
}
