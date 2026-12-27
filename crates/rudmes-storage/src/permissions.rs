//! Strict owner-only filesystem permission helpers (`0700` dir, `0600` file).

use rudmes_core::{AppError, ErrorCode, Result};
use std::fs;
use std::path::{Path, PathBuf};

/// Returns the default local data directory (`~/.local/share/rudmes`).
pub fn default_data_dir() -> Result<PathBuf> {
    if let Some(home) = dirs::home_dir() {
        return Ok(home.join(".local").join("share").join("rudmes"));
    }
    dirs::data_local_dir()
        .map(|d| d.join("rudmes"))
        .ok_or_else(|| AppError::storage("Unable to determine local data directory"))
}

/// Ensures `dir` exists and has `0700` permissions on Unix.
pub fn ensure_secure_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).map_err(|e| {
        AppError::storage(format!("Failed to create directory {}: {e}", dir.display()))
            .with_source(e)
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o700);
        fs::set_permissions(dir, perms).map_err(|e| {
            AppError::storage(format!(
                "Failed to set 0700 permissions on {}: {e}",
                dir.display()
            ))
            .with_source(e)
        })?;
    }
    Ok(())
}

/// Sets `0600` owner-only permissions on `path` on Unix (if it exists).
pub fn ensure_secure_file(path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o600);
        fs::set_permissions(path, perms).map_err(|e| {
            AppError::new(
                ErrorCode::Storage,
                format!("Failed to set 0600 permissions on {}: {e}", path.display()),
            )
            .with_source(e)
        })?;
    }
    Ok(())
}

/// Writes `bytes` atomically using temp file → `sync_all` → `rename`.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| AppError::storage(format!("Path has no parent: {}", path.display())))?;
    ensure_secure_dir(parent)?;

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("rudmes-tmp");
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}", std::process::id()));

    {
        use std::io::Write;
        let mut file = fs::File::create(&tmp_path).map_err(|e| {
            AppError::storage(format!(
                "Failed to create temp file {}: {e}",
                tmp_path.display()
            ))
            .with_source(e)
        })?;
        file.write_all(bytes).map_err(|e| {
            AppError::storage(format!(
                "Failed to write temp file {}: {e}",
                tmp_path.display()
            ))
            .with_source(e)
        })?;
        file.sync_all().map_err(|e| {
            AppError::storage(format!(
                "Failed to fsync temp file {}: {e}",
                tmp_path.display()
            ))
            .with_source(e)
        })?;
    }

    ensure_secure_file(&tmp_path)?;
    fs::rename(&tmp_path, path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        AppError::storage(format!(
            "Failed to atomically replace {}: {e}",
            path.display()
        ))
        .with_source(e)
    })?;
    Ok(())
}
