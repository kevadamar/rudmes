//! Local persistent SQLite WAL storage for `rudmes`.
//!
//! - `state.db`: workspace layout, window geometry, recent files, settings, drafts.
//! - `catalog.db`: disk-backed 3-level database catalog cache with FTS5 index.
//! - `datasources.toml`: Git-safe global/workspace data source configs (zero secrets).

#![forbid(unsafe_code)]

pub mod catalog_store;
pub mod datasource_store;
pub mod history_store;
pub mod migrations;
pub mod permissions;
pub mod settings_sync;
pub mod state_store;

pub use catalog_store::{
    CachedColumn, CachedForeignKey, CachedIndex, CachedObject, CachedSchema, CachedTableDetail,
    CatalogSearchHit, CatalogStore, ObjectDetailRecord, VirtualRelation,
};
pub use datasource_store::{DataSourceScope, DataSourceStore, default_global_datasources_path};
pub use history_store::{
    AttachedFolder, AuditLogEntry, Bookmark, ExecutionLogRecord, HistoryEntry, HistoryStore,
    scrub_sql_literals,
};
pub use permissions::{atomic_write, default_data_dir, ensure_secure_dir, ensure_secure_file};
pub use settings_sync::{PortableSettingsBundle, export_settings_toml, import_settings_toml};
pub use state_store::{DraftRecord, RecentFile, StateStore, WindowState};
