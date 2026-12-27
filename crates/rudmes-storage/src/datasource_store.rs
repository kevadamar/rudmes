//! Git-safe TOML persistence for Global vs Workspace Data Sources (`P1-18`).
//!
//! Uses atomic write-temp-fsync-rename and stores **zero plaintext secrets**
//! (only metadata and opaque Keychain `secret_key_id` references).

use crate::permissions::{atomic_write, default_data_dir};
use rudmes_core::{AppError, DataSourceConfig, DataSourceId, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Scope where a data source configuration is persisted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataSourceScope {
    /// Stored globally at `~/.local/share/rudmes/datasources.toml`.
    Global,
    /// Stored in project workspace at `<workspace>/.rudmes/datasources.toml`.
    Workspace,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct DataSourcesFile {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    data_sources: Vec<DataSourceConfig>,
}

/// Returns the global data sources TOML path (`~/.local/share/rudmes/datasources.toml`).
pub fn default_global_datasources_path() -> Result<PathBuf> {
    Ok(default_data_dir()?.join("datasources.toml"))
}

/// Atomic TOML store managing non-secret [`DataSourceConfig`] lists.
#[derive(Debug, Clone)]
pub struct DataSourceStore {
    global_path: PathBuf,
    workspace_path: Option<PathBuf>,
}

impl DataSourceStore {
    /// Creates a store backed by the default global path and optional workspace root.
    pub fn open_default(workspace_root: Option<&Path>) -> Result<Self> {
        let global_path = default_global_datasources_path()?;
        let workspace_path =
            workspace_root.map(|root| root.join(".rudmes").join("datasources.toml"));
        Ok(Self {
            global_path,
            workspace_path,
        })
    }

    /// Creates a store with explicit paths (useful for headless tests).
    #[must_use]
    pub fn with_paths(global_path: PathBuf, workspace_path: Option<PathBuf>) -> Self {
        Self {
            global_path,
            workspace_path,
        }
    }

    /// Loads data sources from the specified scope.
    pub fn load(&self, scope: DataSourceScope) -> Result<Vec<DataSourceConfig>> {
        let Some(path) = self.path_for(scope) else {
            return Ok(Vec::new());
        };
        if !path.exists() {
            return Ok(Vec::new());
        }
        let text = std::fs::read_to_string(path).map_err(|e| {
            AppError::storage(format!("Failed to read {}: {e}", path.display())).with_source(e)
        })?;
        let parsed: DataSourcesFile = toml::from_str(&text).map_err(|e| {
            AppError::config(format!("Malformed TOML in {}: {e}", path.display())).with_source(e)
        })?;
        Ok(parsed.data_sources)
    }

    /// Loads all data sources paired with their persistence scope.
    pub fn load_all(&self) -> Result<Vec<(DataSourceScope, DataSourceConfig)>> {
        let mut out = Vec::new();
        for cfg in self.load(DataSourceScope::Global)? {
            out.push((DataSourceScope::Global, cfg));
        }
        for cfg in self.load(DataSourceScope::Workspace)? {
            out.push((DataSourceScope::Workspace, cfg));
        }
        Ok(out)
    }

    /// Atomically inserts or updates a data source inside `scope`.
    pub fn upsert(&self, scope: DataSourceScope, config: &DataSourceConfig) -> Result<()> {
        let path = self.path_for(scope).ok_or_else(|| {
            AppError::config("Workspace scope requested, but no workspace directory is open")
        })?;
        let mut list = self.load(scope)?;
        if let Some(existing) = list.iter_mut().find(|c| c.id == config.id) {
            *existing = config.clone();
        } else {
            list.push(config.clone());
        }
        save_list(path, &list)
    }

    /// Removes a data source by ID from whichever scope owns it.
    pub fn remove(&self, id: DataSourceId) -> Result<bool> {
        let mut removed = false;
        for scope in [DataSourceScope::Global, DataSourceScope::Workspace] {
            let Some(path) = self.path_for(scope) else {
                continue;
            };
            if !path.exists() {
                continue;
            }
            let mut list = self.load(scope)?;
            let before = list.len();
            list.retain(|c| c.id != id);
            if list.len() != before {
                save_list(path, &list)?;
                removed = true;
            }
        }
        Ok(removed)
    }

    fn path_for(&self, scope: DataSourceScope) -> Option<&Path> {
        match scope {
            DataSourceScope::Global => Some(&self.global_path),
            DataSourceScope::Workspace => self.workspace_path.as_deref(),
        }
    }
}

fn save_list(path: &Path, list: &[DataSourceConfig]) -> Result<()> {
    let payload = DataSourcesFile {
        version: 1,
        data_sources: list.to_vec(),
    };
    let text = toml::to_string_pretty(&payload)
        .map_err(|e| AppError::storage(format!("Failed to serialize datasources.toml: {e}")))?;
    atomic_write(path, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rudmes_core::DialectId;

    #[test]
    fn global_and_workspace_atomic_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let store = DataSourceStore::with_paths(
            dir.path().join("global.toml"),
            Some(dir.path().join("proj/.rudmes/datasources.toml")),
        );

        let mut pg = DataSourceConfig::production("prod-pg", DialectId::PostgreSql);
        pg.secret_key_id = Some("rudmes:key-1:db".into());
        store.upsert(DataSourceScope::Global, &pg).unwrap();

        let sq = DataSourceConfig::new("local-db", DialectId::Sqlite);
        store.upsert(DataSourceScope::Workspace, &sq).unwrap();

        let all = store.load_all().unwrap();
        assert_eq!(all.len(), 2);

        // Verify raw TOML contains zero password keys.
        let raw = std::fs::read_to_string(dir.path().join("global.toml")).unwrap();
        assert!(raw.contains("secret_key_id"));
        assert!(!raw.contains("password ="));

        assert!(store.remove(pg.id).unwrap());
        assert_eq!(store.load_all().unwrap().len(), 1);
    }
}
