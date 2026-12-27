//! Portable non-secret Settings Sync / Export-Import (`P7-06`).
//!
//! Exports and imports non-secret workspace preferences, formatter profile, and
//! live templates as a single atomic `0600` TOML file.

use crate::permissions::ensure_secure_file;
use rudmes_core::{AppError, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// Portable non-secret settings bundle safe to store in dotfiles/Git.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortableSettingsBundle {
    pub version: u32,
    pub theme_mode: Option<String>,
    pub show_memory_hud: Option<bool>,
    pub preferences: BTreeMap<String, String>,
}

/// Atomically writes `bundle` to `path` with `0600` permissions.
pub fn export_settings_toml(bundle: &PortableSettingsBundle, path: &Path) -> Result<()> {
    let serialized = toml::to_string_pretty(bundle)
        .map_err(|e| AppError::config(format!("Serialize settings failed: {e}")))?;
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, serialized)
        .map_err(|e| AppError::storage(format!("Write temp settings failed: {e}")))?;
    let _ = ensure_secure_file(&tmp);
    std::fs::rename(&tmp, path)
        .map_err(|e| AppError::storage(format!("Atomic rename settings failed: {e}")))?;
    let _ = ensure_secure_file(path);
    Ok(())
}

/// Reads a portable settings TOML bundle from disk.
pub fn import_settings_toml(path: &Path) -> Result<PortableSettingsBundle> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| AppError::storage(format!("Read settings failed: {e}")))?;
    toml::from_str(&content).map_err(|e| AppError::config(format!("Invalid settings TOML: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_portable_settings_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("rudmes-settings.toml");
        let mut bundle = PortableSettingsBundle {
            version: 1,
            theme_mode: Some("dark".into()),
            show_memory_hud: Some(true),
            preferences: BTreeMap::new(),
        };
        bundle
            .preferences
            .insert("sql.indent_width".into(), "4".into());

        export_settings_toml(&bundle, &file).unwrap();
        let loaded = import_settings_toml(&file).unwrap();
        assert_eq!(loaded, bundle);
    }
}
