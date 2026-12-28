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

use parking_lot::Mutex;
use rudmes_core::{
    AppError, DataSourceConfig, DataSourceId, ErrorCode, IntrospectionLevel, ObjectKind, Result,
};
use rudmes_driver::{DatabaseDriver, SessionHandle};
use rudmes_storage::{CachedSchema, CatalogStore, ObjectDetailRecord, VirtualRelation};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::Semaphore;

/// Threshold at which `IntrospectionLevel::Auto` steps down from L2 to L1
/// to keep initial introspection fast and low-impact on huge production schemas.
pub const AUTO_DOWNGRADE_OBJECT_THRESHOLD: usize = 500;

/// Maximum number of schemas on a non-Production server that default to all-selected
/// on first connect (DataGrip-style schema selection). Larger servers & Production
/// servers select only `config.database` (or 0 schemas until chosen in Select Schemas).
pub const AUTO_SELECT_ALL_SCHEMA_LIMIT: usize = 5;

/// When a user explicitly selects more than this many visible schemas on a non-Production
/// server, `IntrospectionLevel::Auto` uses 1-query server-wide L1 discovery + lazy L2.
pub const AUTO_MULTI_SCHEMA_THRESHOLD: usize = 15;

/// Total-object cap per data source after which `IntrospectionLevel::Auto` keeps
/// remaining schemas at L1 until expanded.
pub const AUTO_TOTAL_OBJECT_THRESHOLD: usize = 1_500;

/// Chunk size for SQLite WAL batch writes so large L1 syncs yield smoothly.
const CATALOG_WRITE_CHUNK_SIZE: usize = 500;

/// Maximum number of data sources introspected simultaneously in the background queue.
pub const DEFAULT_MAX_CONCURRENT_INTROSPECTIONS: usize = 2;

/// Coordinates bounded, deduplicated, bulk 3-level introspection into [`CatalogStore`].
#[derive(Debug, Clone)]
pub struct IntrospectionOrchestrator {
    catalog: CatalogStore,
    queue_semaphore: Arc<Semaphore>,
    in_flight: Arc<Mutex<HashSet<DataSourceId>>>,
    in_flight_schemas: Arc<Mutex<HashSet<(DataSourceId, String)>>>,
}

struct InFlightGuard {
    ds_id: DataSourceId,
    in_flight: Arc<Mutex<HashSet<DataSourceId>>>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.in_flight.lock().remove(&self.ds_id);
    }
}

struct InFlightSchemaGuard {
    key: (DataSourceId, String),
    in_flight_schemas: Arc<Mutex<HashSet<(DataSourceId, String)>>>,
}

impl Drop for InFlightSchemaGuard {
    fn drop(&mut self) {
        self.in_flight_schemas.lock().remove(&self.key);
    }
}

impl IntrospectionOrchestrator {
    #[must_use]
    pub fn new(catalog: CatalogStore) -> Self {
        Self::with_max_concurrency(catalog, DEFAULT_MAX_CONCURRENT_INTROSPECTIONS)
    }

    /// Creates an orchestrator with a custom bounded concurrency limit for queued
    /// multi-data-source introspection runs.
    #[must_use]
    pub fn with_max_concurrency(catalog: CatalogStore, max_concurrent: usize) -> Self {
        Self {
            catalog,
            queue_semaphore: Arc::new(Semaphore::new(max_concurrent.max(1))),
            in_flight: Arc::new(Mutex::new(HashSet::new())),
            in_flight_schemas: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// Returns `true` if `ds_id` is currently queued or running introspection.
    #[must_use]
    pub fn is_in_flight(&self, ds_id: DataSourceId) -> bool {
        self.in_flight.lock().contains(&ds_id)
    }

    /// Returns how many data sources are currently queued or actively introspecting.
    #[must_use]
    pub fn in_flight_count(&self) -> usize {
        self.in_flight.lock().len()
    }

    /// Lightweight metadata-only schema name discovery (`SHOW DATABASES` / `SCHEMATA`, < 5 ms,
    /// zero table opens). Applies DataGrip-style default visibility on first connect:
    /// - Small non-PROD servers (`<= 5` schemas): all schemas visible by default.
    /// - Large multi-schema servers (`> 5` schemas) or ANY `PROD` server: only `config.database`
    ///   (if set) starts visible; all other schemas start unchecked (`hidden = true`) until
    ///   the user picks them in `Select Schemas…`.
    /// - Existing user selections are ALWAYS preserved.
    pub async fn discover_schemas_only(
        &self,
        config: &DataSourceConfig,
        driver: &dyn DatabaseDriver,
        session: &dyn SessionHandle,
    ) -> Result<Vec<CachedSchema>> {
        let catalog_read = self.catalog.clone();
        let ds_id = config.id;
        let existing_schemas: HashMap<String, CachedSchema> =
            tokio::task::spawn_blocking(move || {
                catalog_read
                    .list_schemas(ds_id)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|s| (s.schema_name.clone(), s))
                    .collect()
            })
            .await
            .map_err(|e| AppError::storage(format!("read existing schemas task failed: {e}")))?;

        let introspector = driver.introspector();
        let schemas = introspector.list_schemas(session).await?;

        let default_db = config
            .database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let restrict_defaults =
            config.env_tag.is_production() || schemas.len() > AUTO_SELECT_ALL_SCHEMA_LIMIT;

        let merged: Vec<CachedSchema> = schemas
            .iter()
            .map(|s| {
                if let Some(prev) = existing_schemas.get(&s.schema_name) {
                    CachedSchema {
                        catalog_name: s.catalog_name.clone(),
                        schema_name: s.schema_name.clone(),
                        hidden: prev.hidden,
                        level: prev.level,
                    }
                } else {
                    let hidden = if restrict_defaults {
                        !default_db.is_some_and(|db| db.eq_ignore_ascii_case(&s.schema_name))
                    } else {
                        false
                    };
                    CachedSchema {
                        catalog_name: s.catalog_name.clone(),
                        schema_name: s.schema_name.clone(),
                        hidden,
                        level: IntrospectionLevel::Level1,
                    }
                }
            })
            .collect();

        self.upsert_schemas_blocking(config.id, merged.clone())
            .await?;
        Ok(merged)
    }

    /// Runs introspection strictly for the user's selected (non-hidden) schemas in `catalog.db`,
    /// applying:
    /// - Immediate lightweight `discover_schemas_only` (< 5 ms, zero table opens)
    /// - DataGrip-style schema selection: hidden/unselected schemas are NEVER queried on target DB
    /// - Per-data-source deduplication & bounded queue concurrency (`Semaphore`)
    /// - Bulk schema-level metadata reads (`introspect_schema_bulk`, 3 queries/schema)
    /// - Off-runtime `spawn_blocking` batched SQLite WAL writes + O(log N) FTS5 indexing.
    pub async fn introspect_all(
        &self,
        config: &DataSourceConfig,
        driver: &dyn DatabaseDriver,
        session: &dyn SessionHandle,
    ) -> Result<u64> {
        {
            let mut active = self.in_flight.lock();
            if !active.insert(config.id) {
                return Err(AppError::new(
                    ErrorCode::QueryCancelled,
                    format!(
                        "Introspection is already queued or running for '{}'",
                        config.name
                    ),
                ));
            }
        }
        let _guard = InFlightGuard {
            ds_id: config.id,
            in_flight: self.in_flight.clone(),
        };

        let _permit = self.queue_semaphore.acquire().await.map_err(|_| {
            AppError::new(ErrorCode::QueryCancelled, "Introspection queue was closed")
        })?;

        // Discover & persist schema list immediately (< 5 ms, zero table opens), preserving
        // user selections and restricting large/PROD servers to `config.database` by default.
        let initial_schemas = self.discover_schemas_only(config, driver, session).await?;
        let introspector = driver.introspector();

        let hidden_schemas: HashSet<String> = initial_schemas
            .iter()
            .filter(|s| s.hidden)
            .map(|s| s.schema_name.clone())
            .collect();
        let visible_schemas: Vec<CachedSchema> = initial_schemas
            .iter()
            .filter(|s| !s.hidden)
            .cloned()
            .collect();
        let visible_count = visible_schemas.len();

        // Zero schemas selected yet (e.g. brand-new large/PROD server with no default DB):
        // return immediately with 0 table queries — user selects schemas via `Select Schemas…`.
        if visible_count == 0 {
            tracing::info!(
                ds = %config.name,
                total_schemas = initial_schemas.len(),
                "discovered schema list only (0 selected — waiting for user schema selection)"
            );
            return Ok(0);
        }

        // Production safety guard: if user selected > 5 schemas on a Production server under
        // `Auto`, introspect ONLY `config.database` upfront and lazy-load others on expand.
        if config.env_tag.is_production()
            && matches!(config.introspection_level, IntrospectionLevel::Auto)
            && visible_count > 5
        {
            let mut total_objects = 0u64;
            if let Some(default_db) = config
                .database
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && let Some(matched_schema) = visible_schemas
                    .iter()
                    .find(|s| s.schema_name.eq_ignore_ascii_case(default_db))
            {
                let objects = introspector
                    .list_objects(
                        session,
                        &matched_schema.schema_name,
                        IntrospectionLevel::Level1,
                    )
                    .await?;
                if objects.len() <= AUTO_DOWNGRADE_OBJECT_THRESHOLD {
                    total_objects = self
                        .introspect_schema_details_inner(
                            config,
                            driver,
                            session,
                            &matched_schema.schema_name,
                            &objects,
                            IntrospectionLevel::Level2,
                        )
                        .await?;
                    self.upsert_schemas_blocking(
                        config.id,
                        vec![CachedSchema {
                            catalog_name: matched_schema.catalog_name.clone(),
                            schema_name: matched_schema.schema_name.clone(),
                            hidden: false,
                            level: IntrospectionLevel::Level2,
                        }],
                    )
                    .await?;
                } else {
                    for chunk in objects.chunks(CATALOG_WRITE_CHUNK_SIZE) {
                        self.upsert_l1_chunk_blocking(config.id, chunk.to_vec())
                            .await?;
                    }
                    total_objects = objects.len() as u64;
                }
                self.refresh_virtual_relations_blocking(config.id).await?;
            }
            tracing::info!(
                ds = %config.name,
                visible_schemas = visible_count,
                total_schemas = initial_schemas.len(),
                objects = total_objects,
                "catalog introspection complete (PROD zero-spike lazy-first: schemas only + default db)"
            );
            return Ok(total_objects);
        }

        // Only use server-wide 1-query L1 if user explicitly selected > 15 schemas on non-PROD.
        let use_fast_server_l1 = match config.introspection_level {
            IntrospectionLevel::Level1 => visible_count > AUTO_MULTI_SCHEMA_THRESHOLD,
            IntrospectionLevel::Auto => visible_count > AUTO_MULTI_SCHEMA_THRESHOLD,
            IntrospectionLevel::Level2 | IntrospectionLevel::Level3 => false,
        };

        if use_fast_server_l1
            && let Some(all_objects) = introspector.list_all_objects_l1(session).await?
        {
            let visible_objects: Vec<rudmes_driver::ObjectSummary> = all_objects
                .into_iter()
                .filter(|obj| !hidden_schemas.contains(&obj.schema_name))
                .collect();
            let total_objects = visible_objects.len() as u64;

            let mut per_schema_counts: HashMap<String, Vec<rudmes_driver::ObjectSummary>> =
                HashMap::new();
            let default_db = config
                .database
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            if matches!(config.introspection_level, IntrospectionLevel::Auto)
                && let Some(ref db_name) = default_db
            {
                for obj in &visible_objects {
                    if obj.schema_name.eq_ignore_ascii_case(db_name) {
                        per_schema_counts
                            .entry(obj.schema_name.clone())
                            .or_default()
                            .push(obj.clone());
                    }
                }
            }

            for chunk in visible_objects.chunks(CATALOG_WRITE_CHUNK_SIZE) {
                self.upsert_l1_chunk_blocking(config.id, chunk.to_vec())
                    .await?;
                tokio::task::yield_now().await;
            }

            if let Some((active_schema, active_objs)) = per_schema_counts.into_iter().next()
                && !active_objs.is_empty()
                && active_objs.len() <= AUTO_DOWNGRADE_OBJECT_THRESHOLD
            {
                self.introspect_schema_details_inner(
                    config,
                    driver,
                    session,
                    &active_schema,
                    &active_objs,
                    IntrospectionLevel::Level2,
                )
                .await?;
                let upgraded_catalog = initial_schemas
                    .iter()
                    .find(|s| s.schema_name == active_schema)
                    .map(|s| s.catalog_name.clone())
                    .unwrap_or_default();
                self.upsert_schemas_blocking(
                    config.id,
                    vec![CachedSchema {
                        catalog_name: upgraded_catalog,
                        schema_name: active_schema,
                        hidden: false,
                        level: IntrospectionLevel::Level2,
                    }],
                )
                .await?;
            }

            self.refresh_virtual_relations_blocking(config.id).await?;
            tracing::info!(
                ds = %config.name,
                visible_schemas = visible_count,
                total_schemas = initial_schemas.len(),
                objects = total_objects,
                "catalog introspection complete (1-query fast L1 + lazy L2)"
            );
            return Ok(total_objects);
        }

        let mut total_objects = 0u64;
        let mut cached_schemas = Vec::with_capacity(visible_schemas.len());

        for (schema_ix, schema) in visible_schemas.iter().enumerate() {
            if schema_ix > 0 {
                // Cooperative yield keeps local UI/runtime responsive; gentle 15ms pacing on
                // Production environments prevents bursting target DB metadata caches.
                tokio::task::yield_now().await;
                if config.env_tag.is_production() {
                    tokio::time::sleep(std::time::Duration::from_millis(15)).await;
                }
            }
            let objects = introspector
                .list_objects(session, &schema.schema_name, IntrospectionLevel::Level1)
                .await?;
            let effective_level = match config.introspection_level {
                IntrospectionLevel::Auto
                    if objects.len() > AUTO_DOWNGRADE_OBJECT_THRESHOLD
                        || (total_objects as usize + objects.len())
                            > AUTO_TOTAL_OBJECT_THRESHOLD =>
                {
                    IntrospectionLevel::Level1
                }
                IntrospectionLevel::Auto => IntrospectionLevel::Level2,
                explicit => explicit,
            };

            let schema_entry = CachedSchema {
                catalog_name: schema.catalog_name.clone(),
                schema_name: schema.schema_name.clone(),
                hidden: false,
                level: effective_level,
            };
            cached_schemas.push(schema_entry.clone());

            if matches!(effective_level, IntrospectionLevel::Level1) {
                for chunk in objects.chunks(CATALOG_WRITE_CHUNK_SIZE) {
                    self.upsert_l1_chunk_blocking(config.id, chunk.to_vec())
                        .await?;
                }
                total_objects += objects.len() as u64;
                continue;
            }

            let count = self
                .introspect_schema_details_inner(
                    config,
                    driver,
                    session,
                    &schema.schema_name,
                    &objects,
                    effective_level,
                )
                .await?;
            self.upsert_schemas_blocking(config.id, vec![schema_entry])
                .await?;
            total_objects += count;
        }

        self.upsert_schemas_blocking(config.id, cached_schemas)
            .await?;
        self.refresh_virtual_relations_blocking(config.id).await?;
        tracing::info!(
            ds = %config.name,
            visible_schemas = visible_count,
            total_schemas = initial_schemas.len(),
            objects = total_objects,
            "catalog introspection complete (selected schemas bulk batched)"
        );
        Ok(total_objects)
    }

    /// On-demand lazy L2 introspection for a single schema (triggered when expanding an
    /// L1 schema in the Database Explorer). Deduplicates concurrent calls per `(ds_id, schema)`.
    pub async fn introspect_schema(
        &self,
        config: &DataSourceConfig,
        driver: &dyn DatabaseDriver,
        session: &dyn SessionHandle,
        schema_name: &str,
    ) -> Result<u64> {
        let key = (config.id, schema_name.to_string());
        {
            let mut active = self.in_flight_schemas.lock();
            if !active.insert(key.clone()) {
                return Ok(0);
            }
        }
        let _guard = InFlightSchemaGuard {
            key,
            in_flight_schemas: self.in_flight_schemas.clone(),
        };

        let _permit = self.queue_semaphore.acquire().await.map_err(|_| {
            AppError::new(ErrorCode::QueryCancelled, "Introspection queue was closed")
        })?;

        let introspector = driver.introspector();
        let objects = introspector
            .list_objects(session, schema_name, IntrospectionLevel::Level1)
            .await?;

        let (count, target_level) = if objects.len() > AUTO_DOWNGRADE_OBJECT_THRESHOLD
            && matches!(
                config.introspection_level,
                IntrospectionLevel::Auto | IntrospectionLevel::Level1
            ) {
            for chunk in objects.chunks(CATALOG_WRITE_CHUNK_SIZE) {
                self.upsert_l1_chunk_blocking(config.id, chunk.to_vec())
                    .await?;
            }
            (objects.len() as u64, IntrospectionLevel::Level1)
        } else {
            let n = self
                .introspect_schema_details_inner(
                    config,
                    driver,
                    session,
                    schema_name,
                    &objects,
                    IntrospectionLevel::Level2,
                )
                .await?;
            (n, IntrospectionLevel::Level2)
        };

        let catalog_name = objects
            .first()
            .map(|o| o.catalog_name.clone())
            .unwrap_or_default();
        self.upsert_schemas_blocking(
            config.id,
            vec![CachedSchema {
                catalog_name,
                schema_name: schema_name.to_string(),
                hidden: false,
                level: target_level,
            }],
        )
        .await?;
        if !matches!(target_level, IntrospectionLevel::Level1) {
            self.refresh_virtual_relations_blocking(config.id).await?;
        }
        tracing::info!(
            ds = %config.name,
            schema = %schema_name,
            objects = count,
            level = ?target_level,
            "lazy schema introspection complete"
        );
        Ok(count)
    }

    async fn introspect_schema_details_inner(
        &self,
        config: &DataSourceConfig,
        driver: &dyn DatabaseDriver,
        session: &dyn SessionHandle,
        schema_name: &str,
        objects: &[rudmes_driver::ObjectSummary],
        effective_level: IntrospectionLevel,
    ) -> Result<u64> {
        if objects.is_empty() {
            return Ok(0);
        }
        let introspector = driver.introspector();
        let details = if let Some(bulk) = introspector
            .introspect_schema_bulk(session, schema_name, objects, effective_level)
            .await?
        {
            bulk
        } else {
            let mut collected = Vec::with_capacity(objects.len());
            for obj in objects {
                let mut detail = introspector
                    .introspect_object(
                        session,
                        &obj.schema_name,
                        &obj.name,
                        obj.kind,
                        effective_level,
                    )
                    .await?;
                if detail.summary.row_estimate.is_none() {
                    detail.summary.row_estimate = obj.row_estimate;
                }
                if detail.summary.comment.is_none() {
                    detail.summary.comment = obj.comment.clone();
                }
                collected.push(detail);
            }
            collected
        };

        let ddls: Vec<Option<String>> = details
            .iter()
            .map(|detail| {
                detail.ddl_source.clone().or_else(|| {
                    if matches!(detail.summary.kind, ObjectKind::Table) {
                        Some(driver.ddl_generator().generate_create_table(detail))
                    } else {
                        None
                    }
                })
            })
            .collect();

        let count = details.len() as u64;
        let ds_id = config.id;
        let catalog = self.catalog.clone();
        tokio::task::spawn_blocking(move || {
            for (d_chunk, ddl_chunk) in details
                .chunks(CATALOG_WRITE_CHUNK_SIZE)
                .zip(ddls.chunks(CATALOG_WRITE_CHUNK_SIZE))
            {
                let batch: Vec<ObjectDetailRecord<'_>> = d_chunk
                    .iter()
                    .zip(ddl_chunk.iter())
                    .map(|(detail, ddl)| ObjectDetailRecord {
                        ds_id,
                        catalog_name: &detail.summary.catalog_name,
                        schema_name: &detail.summary.schema_name,
                        name: &detail.summary.name,
                        kind: detail.summary.kind,
                        row_estimate: detail.summary.row_estimate,
                        comment: detail.summary.comment.as_deref(),
                        ddl_source: ddl.as_deref(),
                        level: effective_level,
                        columns: &detail.columns,
                        indexes: &detail.indexes,
                        foreign_keys: &detail.foreign_keys,
                    })
                    .collect();
                catalog.upsert_table_details_batch(&batch)?;
            }
            Ok::<_, AppError>(())
        })
        .await
        .map_err(|e| AppError::storage(format!("upsert details task failed: {e}")))??;

        Ok(count)
    }

    async fn upsert_schemas_blocking(
        &self,
        ds_id: DataSourceId,
        schemas: Vec<CachedSchema>,
    ) -> Result<()> {
        let catalog = self.catalog.clone();
        tokio::task::spawn_blocking(move || catalog.upsert_schemas(ds_id, &schemas))
            .await
            .map_err(|e| AppError::storage(format!("upsert schemas task failed: {e}")))?
    }

    async fn upsert_l1_chunk_blocking(
        &self,
        ds_id: DataSourceId,
        objects: Vec<rudmes_driver::ObjectSummary>,
    ) -> Result<()> {
        let catalog = self.catalog.clone();
        tokio::task::spawn_blocking(move || {
            let batch: Vec<ObjectDetailRecord<'_>> = objects
                .iter()
                .map(|obj| ObjectDetailRecord {
                    ds_id,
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
                })
                .collect();
            catalog.upsert_table_details_batch(&batch)
        })
        .await
        .map_err(|e| AppError::storage(format!("upsert L1 chunk task failed: {e}")))?
    }

    async fn refresh_virtual_relations_blocking(&self, ds_id: DataSourceId) -> Result<usize> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.refresh_virtual_relations(ds_id))
            .await
            .map_err(|e| AppError::storage(format!("virtual relations task failed: {e}")))?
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
        let catalog = self.catalog.clone();
        let ds_id = config.id;
        let id = tokio::task::spawn_blocking(move || {
            catalog.upsert_table_detail(&ObjectDetailRecord {
                ds_id,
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
            })
        })
        .await
        .map_err(|e| AppError::storage(format!("refresh fragment task failed: {e}")))??;
        let _ = self.refresh_virtual_relations_blocking(config.id).await?;
        Ok(id)
    }

    /// Detects implicit foreign keys matching `<table_singular>_id` → `<table>.id`
    /// where no physical FK exists yet (`NameBasedRelationProvider` parity).
    ///
    /// Skips Level-1 objects (no column details loaded yet) and caps scan depth to
    /// prevent runaway SQLite query storms on 20k+ object servers.
    pub fn refresh_virtual_relations(&self, ds_id: DataSourceId) -> Result<usize> {
        let objects = self.catalog.list_objects(ds_id, None, None, 10_000)?;
        let detailed_tables: Vec<_> = objects
            .into_iter()
            .filter(|obj| {
                matches!(obj.kind, ObjectKind::Table)
                    && !matches!(obj.level, IntrospectionLevel::Level1)
            })
            .take(1_500)
            .collect();
        if detailed_tables.is_empty() {
            return Ok(0);
        }

        let mut table_lookup: HashMap<String, (String, String)> = HashMap::new();
        let mut details = Vec::with_capacity(detailed_tables.len());

        for obj in detailed_tables {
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
    pub fn forget_schema(&self, ds_id: DataSourceId, schema: &str) -> Result<()> {
        self.catalog.forget_schema(ds_id, schema)
    }

    /// Drops all cached metadata for a data source (`ForgetModel`).
    pub fn forget_model(&self, ds_id: DataSourceId) -> Result<()> {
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

    #[tokio::test]
    async fn bulk_introspection_avoids_n_plus_one_and_deduplicates_in_flight() {
        use async_trait::async_trait;
        use rudmes_core::{DialectId, SqlValue};
        use rudmes_driver::{
            CancelHandle, CatalogIntrospector, ConnectContext, DdlGenerator, DiagnosticsReport,
            ExplainNode, ExplainProvider, ObjectSummary, QueryBatch, QueryResult, SchemaInfo,
            TableDetailInfo, TypeSystem,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::sync::mpsc;

        struct NoopCancel;
        #[async_trait]
        impl CancelHandle for NoopCancel {
            async fn cancel(&self) -> Result<()> {
                Ok(())
            }
        }

        struct MockSession;
        #[async_trait]
        impl SessionHandle for MockSession {
            fn dialect(&self) -> DialectId {
                DialectId::MySql
            }
            async fn ping(&self) -> Result<DiagnosticsReport> {
                Ok(DiagnosticsReport {
                    server_version: "8.4".into(),
                    latency_ms: 1.0,
                    tls_active: false,
                    current_database: None,
                })
            }
            async fn execute(&self, _sql: &str, _params: &[SqlValue]) -> Result<QueryResult> {
                Ok(QueryResult {
                    columns: Vec::new(),
                    rows: Vec::new(),
                    affected_rows: None,
                    execution_ms: 0.1,
                })
            }
            async fn execute_stream(
                &self,
                _sql: &str,
                _params: &[SqlValue],
                _tx: mpsc::Sender<Result<QueryBatch>>,
            ) -> Result<()> {
                Ok(())
            }
            async fn begin_transaction(&self) -> Result<()> {
                Ok(())
            }
            async fn commit(&self) -> Result<()> {
                Ok(())
            }
            async fn rollback(&self) -> Result<()> {
                Ok(())
            }
            async fn set_read_only(&self, _ro: bool) -> Result<()> {
                Ok(())
            }
            fn cancel_handle(&self) -> Arc<dyn CancelHandle> {
                Arc::new(NoopCancel)
            }
            fn is_alive(&self) -> bool {
                true
            }
            async fn close(&self) -> Result<()> {
                Ok(())
            }
        }

        struct MockTypeSys;
        impl TypeSystem for MockTypeSys {
            fn dialect(&self) -> DialectId {
                DialectId::MySql
            }
        }

        struct MockDdl;
        impl DdlGenerator for MockDdl {
            fn dialect(&self) -> DialectId {
                DialectId::MySql
            }
            fn generate_create_table(&self, d: &TableDetailInfo) -> String {
                format!("CREATE TABLE `{}` ();", d.summary.name)
            }
        }

        struct MockExplain;
        #[async_trait]
        impl ExplainProvider for MockExplain {
            async fn explain(
                &self,
                _s: &dyn SessionHandle,
                _sql: &str,
                _analyze: bool,
            ) -> Result<ExplainNode> {
                Ok(ExplainNode {
                    operator: "SCAN".into(),
                    relation: None,
                    estimated_cost: None,
                    estimated_rows: None,
                    actual_time_ms: None,
                    actual_rows: None,
                    detail: String::new(),
                    children: Vec::new(),
                })
            }
        }

        struct MockBulkIntrospector {
            bulk_calls: Arc<AtomicUsize>,
            per_obj_calls: Arc<AtomicUsize>,
            delay_ms: u64,
        }

        #[async_trait]
        impl CatalogIntrospector for MockBulkIntrospector {
            async fn list_schemas(&self, _s: &dyn SessionHandle) -> Result<Vec<SchemaInfo>> {
                Ok(vec![SchemaInfo {
                    catalog_name: String::new(),
                    schema_name: "fnb_pos".into(),
                }])
            }

            async fn list_objects(
                &self,
                _s: &dyn SessionHandle,
                schema: &str,
                _level: IntrospectionLevel,
            ) -> Result<Vec<ObjectSummary>> {
                Ok((0..25)
                    .map(|i| ObjectSummary {
                        catalog_name: String::new(),
                        schema_name: schema.into(),
                        name: format!("tbl_{i}"),
                        kind: ObjectKind::Table,
                        row_estimate: Some(10),
                        comment: None,
                    })
                    .collect())
            }

            async fn introspect_object(
                &self,
                _s: &dyn SessionHandle,
                schema: &str,
                name: &str,
                kind: ObjectKind,
                _level: IntrospectionLevel,
            ) -> Result<TableDetailInfo> {
                self.per_obj_calls.fetch_add(1, Ordering::SeqCst);
                Ok(TableDetailInfo {
                    summary: ObjectSummary {
                        catalog_name: String::new(),
                        schema_name: schema.into(),
                        name: name.into(),
                        kind,
                        row_estimate: None,
                        comment: None,
                    },
                    columns: Vec::new(),
                    indexes: Vec::new(),
                    foreign_keys: Vec::new(),
                    ddl_source: None,
                })
            }

            async fn introspect_schema_bulk(
                &self,
                _s: &dyn SessionHandle,
                _schema: &str,
                objects: &[ObjectSummary],
                _level: IntrospectionLevel,
            ) -> Result<Option<Vec<TableDetailInfo>>> {
                self.bulk_calls.fetch_add(1, Ordering::SeqCst);
                if self.delay_ms > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(self.delay_ms)).await;
                }
                Ok(Some(
                    objects
                        .iter()
                        .cloned()
                        .map(|summary| TableDetailInfo {
                            summary,
                            columns: vec![CachedColumn {
                                ordinal: 1,
                                name: "id".into(),
                                data_type: "BIGINT".into(),
                                nullable: false,
                                primary_key: true,
                                default_expr: None,
                                is_generated: false,
                                comment: None,
                            }],
                            indexes: Vec::new(),
                            foreign_keys: Vec::new(),
                            ddl_source: None,
                        })
                        .collect(),
                ))
            }
        }

        struct MockDriver {
            types: MockTypeSys,
            intro: MockBulkIntrospector,
            ddl: MockDdl,
            explain: MockExplain,
        }

        #[async_trait]
        impl DatabaseDriver for MockDriver {
            fn dialect(&self) -> DialectId {
                DialectId::MySql
            }
            async fn connect(&self, _ctx: ConnectContext) -> Result<Arc<dyn SessionHandle>> {
                Ok(Arc::new(MockSession))
            }
            fn type_system(&self) -> &dyn TypeSystem {
                &self.types
            }
            fn introspector(&self) -> &dyn CatalogIntrospector {
                &self.intro
            }
            fn ddl_generator(&self) -> &dyn DdlGenerator {
                &self.ddl
            }
            fn explain_provider(&self) -> &dyn ExplainProvider {
                &self.explain
            }
        }

        let catalog = CatalogStore::open_in_memory().unwrap();
        let orch = IntrospectionOrchestrator::with_max_concurrency(catalog.clone(), 2);
        let bulk_calls = Arc::new(AtomicUsize::new(0));
        let per_obj_calls = Arc::new(AtomicUsize::new(0));
        let driver = Arc::new(MockDriver {
            types: MockTypeSys,
            intro: MockBulkIntrospector {
                bulk_calls: bulk_calls.clone(),
                per_obj_calls: per_obj_calls.clone(),
                delay_ms: 40,
            },
            ddl: MockDdl,
            explain: MockExplain,
        });
        let session = Arc::new(MockSession);
        let cfg = DataSourceConfig::new("Local MySQL", DialectId::MySql);

        // Two simultaneous refreshes on the SAME DS: second must deduplicate cleanly!
        let (r1, r2) = tokio::join!(
            orch.introspect_all(&cfg, driver.as_ref(), session.as_ref()),
            orch.introspect_all(&cfg, driver.as_ref(), session.as_ref()),
        );
        let (ok_count, err_count) = match (r1, r2) {
            (Ok(n), Err(_)) | (Err(_), Ok(n)) => (n, 1usize),
            other => panic!("expected 1 success + 1 deduped error, got {other:?}"),
        };
        assert_eq!(ok_count, 25);
        assert_eq!(err_count, 1);
        assert_eq!(bulk_calls.load(Ordering::SeqCst), 1);
        assert_eq!(per_obj_calls.load(Ordering::SeqCst), 0);
        assert!(!orch.is_in_flight(cfg.id));
        assert_eq!(
            catalog.list_objects(cfg.id, None, None, 100).unwrap().len(),
            25
        );
    }

    #[tokio::test]
    async fn multi_schema_auto_uses_single_query_l1_and_lazy_l2_on_expand() {
        use async_trait::async_trait;
        use rudmes_core::{DialectId, SqlValue};
        use rudmes_driver::{
            CancelHandle, CatalogIntrospector, ConnectContext, DdlGenerator, DiagnosticsReport,
            ExplainNode, ExplainProvider, ObjectSummary, QueryBatch, QueryResult, SchemaInfo,
            TableDetailInfo, TypeSystem,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::sync::mpsc;

        struct NoopCancel;
        #[async_trait]
        impl CancelHandle for NoopCancel {
            async fn cancel(&self) -> Result<()> {
                Ok(())
            }
        }

        struct MockSession;
        #[async_trait]
        impl SessionHandle for MockSession {
            fn dialect(&self) -> DialectId {
                DialectId::MySql
            }
            async fn ping(&self) -> Result<DiagnosticsReport> {
                Ok(DiagnosticsReport {
                    server_version: "8.4".into(),
                    latency_ms: 1.0,
                    tls_active: false,
                    current_database: None,
                })
            }
            async fn execute(&self, _sql: &str, _params: &[SqlValue]) -> Result<QueryResult> {
                Ok(QueryResult {
                    columns: Vec::new(),
                    rows: Vec::new(),
                    affected_rows: None,
                    execution_ms: 0.1,
                })
            }
            async fn execute_stream(
                &self,
                _sql: &str,
                _params: &[SqlValue],
                _tx: mpsc::Sender<Result<QueryBatch>>,
            ) -> Result<()> {
                Ok(())
            }
            async fn begin_transaction(&self) -> Result<()> {
                Ok(())
            }
            async fn commit(&self) -> Result<()> {
                Ok(())
            }
            async fn rollback(&self) -> Result<()> {
                Ok(())
            }
            async fn set_read_only(&self, _ro: bool) -> Result<()> {
                Ok(())
            }
            fn cancel_handle(&self) -> Arc<dyn CancelHandle> {
                Arc::new(NoopCancel)
            }
            fn is_alive(&self) -> bool {
                true
            }
            async fn close(&self) -> Result<()> {
                Ok(())
            }
        }

        struct MockTypeSys;
        impl TypeSystem for MockTypeSys {
            fn dialect(&self) -> DialectId {
                DialectId::MySql
            }
        }

        struct MockDdl;
        impl DdlGenerator for MockDdl {
            fn dialect(&self) -> DialectId {
                DialectId::MySql
            }
            fn generate_create_table(&self, d: &TableDetailInfo) -> String {
                format!("CREATE TABLE `{}` ();", d.summary.name)
            }
        }

        struct MockExplain;
        #[async_trait]
        impl ExplainProvider for MockExplain {
            async fn explain(
                &self,
                _s: &dyn SessionHandle,
                _sql: &str,
                _analyze: bool,
            ) -> Result<ExplainNode> {
                Ok(ExplainNode {
                    operator: "SCAN".into(),
                    relation: None,
                    estimated_cost: None,
                    estimated_rows: None,
                    actual_time_ms: None,
                    actual_rows: None,
                    detail: String::new(),
                    children: Vec::new(),
                })
            }
        }

        struct MultiSchemaIntrospector {
            all_l1_calls: Arc<AtomicUsize>,
            bulk_calls: Arc<AtomicUsize>,
        }

        #[async_trait]
        impl CatalogIntrospector for MultiSchemaIntrospector {
            async fn list_schemas(&self, _s: &dyn SessionHandle) -> Result<Vec<SchemaInfo>> {
                Ok((0..20)
                    .map(|i| SchemaInfo {
                        catalog_name: String::new(),
                        schema_name: format!("tenant_{i:02}"),
                    })
                    .collect())
            }

            async fn list_objects(
                &self,
                _s: &dyn SessionHandle,
                schema: &str,
                _level: IntrospectionLevel,
            ) -> Result<Vec<ObjectSummary>> {
                Ok((0..5)
                    .map(|j| ObjectSummary {
                        catalog_name: String::new(),
                        schema_name: schema.into(),
                        name: format!("tbl_{j}"),
                        kind: ObjectKind::Table,
                        row_estimate: Some(42),
                        comment: None,
                    })
                    .collect())
            }

            async fn list_all_objects_l1(
                &self,
                _s: &dyn SessionHandle,
            ) -> Result<Option<Vec<ObjectSummary>>> {
                self.all_l1_calls.fetch_add(1, Ordering::SeqCst);
                let mut out = Vec::with_capacity(100);
                for i in 0..20 {
                    for j in 0..5 {
                        out.push(ObjectSummary {
                            catalog_name: String::new(),
                            schema_name: format!("tenant_{i:02}"),
                            name: format!("tbl_{j}"),
                            kind: ObjectKind::Table,
                            row_estimate: Some(42),
                            comment: None,
                        });
                    }
                }
                Ok(Some(out))
            }

            async fn introspect_object(
                &self,
                _s: &dyn SessionHandle,
                schema: &str,
                name: &str,
                kind: ObjectKind,
                _level: IntrospectionLevel,
            ) -> Result<TableDetailInfo> {
                Ok(TableDetailInfo {
                    summary: ObjectSummary {
                        catalog_name: String::new(),
                        schema_name: schema.into(),
                        name: name.into(),
                        kind,
                        row_estimate: None,
                        comment: None,
                    },
                    columns: Vec::new(),
                    indexes: Vec::new(),
                    foreign_keys: Vec::new(),
                    ddl_source: None,
                })
            }

            async fn introspect_schema_bulk(
                &self,
                _s: &dyn SessionHandle,
                _schema: &str,
                objects: &[ObjectSummary],
                _level: IntrospectionLevel,
            ) -> Result<Option<Vec<TableDetailInfo>>> {
                self.bulk_calls.fetch_add(1, Ordering::SeqCst);
                Ok(Some(
                    objects
                        .iter()
                        .cloned()
                        .map(|summary| TableDetailInfo {
                            summary,
                            columns: vec![CachedColumn {
                                ordinal: 1,
                                name: "id".into(),
                                data_type: "BIGINT".into(),
                                nullable: false,
                                primary_key: true,
                                default_expr: None,
                                is_generated: false,
                                comment: None,
                            }],
                            indexes: Vec::new(),
                            foreign_keys: Vec::new(),
                            ddl_source: None,
                        })
                        .collect(),
                ))
            }
        }

        struct MultiDriver {
            types: MockTypeSys,
            intro: MultiSchemaIntrospector,
            ddl: MockDdl,
            explain: MockExplain,
        }

        #[async_trait]
        impl DatabaseDriver for MultiDriver {
            fn dialect(&self) -> DialectId {
                DialectId::MySql
            }
            async fn connect(&self, _ctx: ConnectContext) -> Result<Arc<dyn SessionHandle>> {
                Ok(Arc::new(MockSession))
            }
            fn type_system(&self) -> &dyn TypeSystem {
                &self.types
            }
            fn introspector(&self) -> &dyn CatalogIntrospector {
                &self.intro
            }
            fn ddl_generator(&self) -> &dyn DdlGenerator {
                &self.ddl
            }
            fn explain_provider(&self) -> &dyn ExplainProvider {
                &self.explain
            }
        }

        let catalog = CatalogStore::open_in_memory().unwrap();
        let orch = IntrospectionOrchestrator::new(catalog.clone());
        let all_l1_calls = Arc::new(AtomicUsize::new(0));
        let bulk_calls = Arc::new(AtomicUsize::new(0));
        let driver = MultiDriver {
            types: MockTypeSys,
            intro: MultiSchemaIntrospector {
                all_l1_calls: all_l1_calls.clone(),
                bulk_calls: bulk_calls.clone(),
            },
            ddl: MockDdl,
            explain: MockExplain,
        };
        let session = MockSession;
        let mut cfg = DataSourceConfig::new("Multi Tenant Dev", DialectId::MySql);
        cfg.database = Some("tenant_00".into());

        // First sync on a 20-schema server defaults to ONLY `config.database` (`tenant_00`)
        // visible — zero full-server `list_all_objects_l1` scan!
        let count = orch.introspect_all(&cfg, &driver, &session).await.unwrap();
        assert_eq!(count, 5);
        assert_eq!(all_l1_calls.load(Ordering::SeqCst), 0);
        assert_eq!(bulk_calls.load(Ordering::SeqCst), 1);

        let schemas = catalog.list_schemas(cfg.id).unwrap();
        assert_eq!(schemas.len(), 20);
        let t0 = schemas
            .iter()
            .find(|s| s.schema_name == "tenant_00")
            .unwrap();
        assert!(!t0.hidden);
        assert_eq!(t0.level, IntrospectionLevel::Level2);
        let t5 = schemas
            .iter()
            .find(|s| s.schema_name == "tenant_05")
            .unwrap();
        assert!(t5.hidden);

        // User explicitly selects ALL 20 schemas -> switches to 1-query fast L1 + lazy L2!
        let all_names: HashSet<String> = schemas.iter().map(|s| s.schema_name.clone()).collect();
        catalog.set_schemas_visibility(cfg.id, &all_names).unwrap();
        let all_count = orch.introspect_all(&cfg, &driver, &session).await.unwrap();
        assert_eq!(all_count, 100);
        assert_eq!(all_l1_calls.load(Ordering::SeqCst), 1);

        // Expanding `tenant_05` triggers lazy L2 upgrade cleanly.
        let upgraded = orch
            .introspect_schema(&cfg, &driver, &session, "tenant_05")
            .await
            .unwrap();
        assert_eq!(upgraded, 5);
        let schemas_after = catalog.list_schemas(cfg.id).unwrap();
        assert_eq!(
            schemas_after
                .iter()
                .find(|s| s.schema_name == "tenant_05")
                .unwrap()
                .level,
            IntrospectionLevel::Level2
        );

        // Production multi-schema server with no default DB starts with 0 selected schemas
        // and runs ZERO table queries (`list_all_objects_l1` = 0, `bulk_calls` unchanged).
        let mut prod_cfg = DataSourceConfig::new("POSLite PROD", DialectId::MySql);
        prod_cfg.env_tag = rudmes_core::EnvironmentTag::Production;
        prod_cfg.database = None;
        let l1_before = all_l1_calls.load(Ordering::SeqCst);
        let bulk_before = bulk_calls.load(Ordering::SeqCst);
        let prod_count = orch
            .introspect_all(&prod_cfg, &driver, &session)
            .await
            .unwrap();
        assert_eq!(prod_count, 0);
        assert_eq!(all_l1_calls.load(Ordering::SeqCst), l1_before);
        assert_eq!(bulk_calls.load(Ordering::SeqCst), bulk_before);
        let prod_schemas = catalog.list_schemas(prod_cfg.id).unwrap();
        assert_eq!(prod_schemas.len(), 20);
        assert!(prod_schemas.iter().all(|s| s.hidden));

        // User picks ONLY 2 schemas on PROD -> introspects strictly those 2 schemas!
        let picked: HashSet<String> = ["tenant_01".into(), "tenant_02".into()].into();
        catalog
            .set_schemas_visibility(prod_cfg.id, &picked)
            .unwrap();
        let picked_count = orch
            .introspect_all(&prod_cfg, &driver, &session)
            .await
            .unwrap();
        assert_eq!(picked_count, 10);
        assert_eq!(all_l1_calls.load(Ordering::SeqCst), l1_before);
        assert_eq!(bulk_calls.load(Ordering::SeqCst), bulk_before + 2);
    }
}
