//! 3-Level Catalog Introspection orchestrator, Fragment Refresh, Virtual FK
//! detector (`<table_singular>_id`), and dialect-aware DDL helpers.

#![forbid(unsafe_code)]

pub mod ddl_planner;
pub mod ddl_source;
pub mod diff;
pub mod full_text_search;

pub use ddl_planner::{TableModification, plan_alter_table, plan_grant_statement};
pub use ddl_source::load_ddl_folder_into_catalog;
pub use diff::{DiffStatus, SchemaDiffEntry, build_migration_script, diff_schemas};
pub use full_text_search::{
    TableSearchTask, active_queries_sql, build_execute_routine_sql, plan_full_text_search,
    terminate_query_sql,
};

use rudmes_core::{DataSourceConfig, IntrospectionLevel, ObjectKind, Result};
use rudmes_driver::{DatabaseDriver, SessionHandle};
use rudmes_storage::{CachedSchema, CatalogStore, ObjectDetailRecord, VirtualRelation};
use std::collections::{HashMap, HashSet};

/// Threshold at which `IntrospectionLevel::Auto` steps down from L3 to L1
/// to keep initial introspection fast on huge production schemas.
pub const AUTO_DOWNGRADE_OBJECT_THRESHOLD: usize = 500;

/// Coordinates 3-level introspection into the disk-backed [`CatalogStore`].
#[derive(Debug, Clone)]
pub struct IntrospectionOrchestrator {
    catalog: CatalogStore,
}

impl IntrospectionOrchestrator {
    #[must_use]
    pub fn new(catalog: CatalogStore) -> Self {
        Self { catalog }
    }

    /// Runs full introspection for `config` into `catalog.db`, applying `Auto`
    /// depth scaling and virtual FK detection afterwards.
    pub async fn introspect_all(
        &self,
        config: &DataSourceConfig,
        driver: &dyn DatabaseDriver,
        session: &dyn SessionHandle,
    ) -> Result<u64> {
        let introspector = driver.introspector();
        let schemas = introspector.list_schemas(session).await?;

        let mut total_objects = 0u64;
        let mut cached_schemas = Vec::with_capacity(schemas.len());

        for schema in &schemas {
            let objects = introspector
                .list_objects(session, &schema.schema_name, IntrospectionLevel::Level1)
                .await?;
            let effective_level = match config.introspection_level {
                IntrospectionLevel::Auto if objects.len() > AUTO_DOWNGRADE_OBJECT_THRESHOLD => {
                    IntrospectionLevel::Level1
                }
                IntrospectionLevel::Auto => IntrospectionLevel::Level2,
                explicit => explicit,
            };

            cached_schemas.push(CachedSchema {
                catalog_name: schema.catalog_name.clone(),
                schema_name: schema.schema_name.clone(),
                hidden: false,
                level: effective_level,
            });

            for obj in objects {
                if matches!(effective_level, IntrospectionLevel::Level1) {
                    self.catalog.upsert_table_detail(&ObjectDetailRecord {
                        ds_id: config.id,
                        catalog_name: &obj.catalog_name,
                        schema_name: &obj.schema_name,
                        name: &obj.name,
                        kind: obj.kind,
                        row_estimate: obj.row_estimate,
                        comment: obj.comment.as_deref(),
                        ddl_source: None,
                        level: IntrospectionLevel::Level1,
                        columns: &[],
                        indexes: &[],
                        foreign_keys: &[],
                    })?;
                } else {
                    let detail = introspector
                        .introspect_object(
                            session,
                            &obj.schema_name,
                            &obj.name,
                            obj.kind,
                            effective_level,
                        )
                        .await?;
                    let generated_ddl = detail.ddl_source.clone().or_else(|| {
                        if matches!(obj.kind, ObjectKind::Table) {
                            Some(driver.ddl_generator().generate_create_table(&detail))
                        } else {
                            None
                        }
                    });
                    self.catalog.upsert_table_detail(&ObjectDetailRecord {
                        ds_id: config.id,
                        catalog_name: &detail.summary.catalog_name,
                        schema_name: &detail.summary.schema_name,
                        name: &detail.summary.name,
                        kind: detail.summary.kind,
                        row_estimate: detail.summary.row_estimate.or(obj.row_estimate),
                        comment: detail.summary.comment.as_deref().or(obj.comment.as_deref()),
                        ddl_source: generated_ddl.as_deref(),
                        level: effective_level,
                        columns: &detail.columns,
                        indexes: &detail.indexes,
                        foreign_keys: &detail.foreign_keys,
                    })?;
                }
                total_objects += 1;
            }
        }

        self.catalog.upsert_schemas(config.id, &cached_schemas)?;
        let _ = self.refresh_virtual_relations(config.id)?;
        tracing::info!(
            ds = %config.name,
            schemas = cached_schemas.len(),
            objects = total_objects,
            "catalog introspection complete"
        );
        Ok(total_objects)
    }

    /// Fragment refresh: re-introspects a single table/view at full L3 depth.
    pub async fn refresh_fragment(
        &self,
        config: &DataSourceConfig,
        driver: &dyn DatabaseDriver,
        session: &dyn SessionHandle,
        schema: &str,
        name: &str,
        kind: ObjectKind,
    ) -> Result<i64> {
        let detail = driver
            .introspector()
            .introspect_object(session, schema, name, kind, IntrospectionLevel::Level3)
            .await?;
        let ddl = detail
            .ddl_source
            .clone()
            .or_else(|| Some(driver.ddl_generator().generate_create_table(&detail)));
        let id = self.catalog.upsert_table_detail(&ObjectDetailRecord {
            ds_id: config.id,
            catalog_name: &detail.summary.catalog_name,
            schema_name: &detail.summary.schema_name,
            name: &detail.summary.name,
            kind: detail.summary.kind,
            row_estimate: detail.summary.row_estimate,
            comment: detail.summary.comment.as_deref(),
            ddl_source: ddl.as_deref(),
            level: IntrospectionLevel::Level3,
            columns: &detail.columns,
            indexes: &detail.indexes,
            foreign_keys: &detail.foreign_keys,
        })?;
        let _ = self.refresh_virtual_relations(config.id)?;
        Ok(id)
    }

    /// Detects implicit foreign keys matching `<table_singular>_id` → `<table>.id`
    /// where no physical FK exists yet (`NameBasedRelationProvider` parity).
    pub fn refresh_virtual_relations(&self, ds_id: rudmes_core::DataSourceId) -> Result<usize> {
        let objects = self.catalog.list_objects(ds_id, None, None, 10_000)?;
        let mut table_lookup: HashMap<String, (String, String)> = HashMap::new();
        let mut details = Vec::with_capacity(objects.len());

        for obj in objects {
            if !matches!(obj.kind, ObjectKind::Table) {
                continue;
            }
            if let Some(detail) = self.catalog.get_table_detail(obj.id)? {
                let has_id_pk = detail
                    .columns
                    .iter()
                    .any(|c| c.primary_key && c.name.eq_ignore_ascii_case("id"));
                if has_id_pk {
                    table_lookup.insert(
                        obj.name.to_ascii_lowercase(),
                        (obj.schema_name.clone(), obj.name.clone()),
                    );
                }
                details.push(detail);
            }
        }

        let mut virtual_rels = Vec::new();
        for detail in &details {
            let physical_from: HashSet<String> = detail
                .foreign_keys
                .iter()
                .flat_map(|fk| fk.from_columns.iter().map(|c| c.to_ascii_lowercase()))
                .collect();

            for col in &detail.columns {
                let col_lower = col.name.to_ascii_lowercase();
                if physical_from.contains(&col_lower) {
                    continue;
                }
                let Some(stem) = col_lower.strip_suffix("_id") else {
                    continue;
                };
                if stem.is_empty() {
                    continue;
                }
                let candidates = [stem.to_string(), format!("{stem}s"), format!("{stem}es")];
                for cand in candidates {
                    if let Some((to_schema, to_table)) = table_lookup.get(&cand)
                        && !(to_schema == &detail.object.schema_name
                            && to_table == &detail.object.name)
                    {
                        virtual_rels.push(VirtualRelation {
                            from_schema: detail.object.schema_name.clone(),
                            from_table: detail.object.name.clone(),
                            from_column: col.name.clone(),
                            to_schema: to_schema.clone(),
                            to_table: to_table.clone(),
                            to_column: "id".to_string(),
                        });
                        break;
                    }
                }
            }
        }

        let count = virtual_rels.len();
        self.catalog
            .replace_virtual_relations(ds_id, &virtual_rels)?;
        Ok(count)
    }

    /// Drops cached metadata for one schema (`ForgetSchema`).
    pub fn forget_schema(&self, ds_id: rudmes_core::DataSourceId, schema: &str) -> Result<()> {
        self.catalog.forget_schema(ds_id, schema)
    }

    /// Drops all cached metadata for a data source (`ForgetModel`).
    pub fn forget_model(&self, ds_id: rudmes_core::DataSourceId) -> Result<()> {
        self.catalog.forget_datasource(ds_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rudmes_core::DataSourceId;
    use rudmes_storage::CachedColumn;

    #[test]
    fn detects_virtual_foreign_keys_by_naming_convention() {
        let catalog = CatalogStore::open_in_memory().unwrap();
        let orch = IntrospectionOrchestrator::new(catalog.clone());
        let ds_id = DataSourceId::new();

        catalog
            .upsert_table_detail(&ObjectDetailRecord {
                ds_id,
                catalog_name: "",
                schema_name: "public",
                name: "users",
                kind: ObjectKind::Table,
                row_estimate: None,
                comment: None,
                ddl_source: None,
                level: IntrospectionLevel::Level2,
                columns: &[CachedColumn {
                    ordinal: 1,
                    name: "id".into(),
                    data_type: "BIGINT".into(),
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

        catalog
            .upsert_table_detail(&ObjectDetailRecord {
                ds_id,
                catalog_name: "",
                schema_name: "public",
                name: "orders",
                kind: ObjectKind::Table,
                row_estimate: None,
                comment: None,
                ddl_source: None,
                level: IntrospectionLevel::Level2,
                columns: &[
                    CachedColumn {
                        ordinal: 1,
                        name: "id".into(),
                        data_type: "BIGINT".into(),
                        nullable: false,
                        primary_key: true,
                        default_expr: None,
                        is_generated: false,
                        comment: None,
                    },
                    CachedColumn {
                        ordinal: 2,
                        name: "user_id".into(),
                        data_type: "BIGINT".into(),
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

        let detected = orch.refresh_virtual_relations(ds_id).unwrap();
        assert_eq!(detected, 1);
        let rels = catalog.list_virtual_relations(ds_id).unwrap();
        assert_eq!(rels[0].from_table, "orders");
        assert_eq!(rels[0].from_column, "user_id");
        assert_eq!(rels[0].to_table, "users");
        assert_eq!(rels[0].to_column, "id");
    }
}
