//! Safe Native CLI Dump/Restore Wrapper (`P5-07`) & `DumpToSqlDataSource` (`P5-16`).
//!
//! Security rules enforced structurally:
//! - Direct `Command::args` execution (never `sh -c`!).
//! - Password NEVER passed on CLI args — written to an RAII `0600` temp file
//!   (`PGPASSFILE` / MySQL `--defaults-extra-file`) that is zeroed & deleted on drop.

use rudmes_core::{
    AppError, DataSourceConfig, DataSourceId, DialectId, ObjectKind, Result, SecretString,
};
use rudmes_storage::CatalogStore;
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;
use zeroize::Zeroize;

/// Prepared native dump command safe to display and execute via `std::process::Command`.
#[derive(Debug)]
pub struct PreparedCliCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env_vars: Vec<(String, String)>,
    /// Holds RAII `0600` credential file alive until the child process exits.
    _secret_file: Option<NamedTempFile>,
}

impl PreparedCliCommand {
    /// Human-readable command preview containing zero secrets.
    #[must_use]
    pub fn preview_line(&self) -> String {
        format!("{} {}", self.program.display(), self.args.join(" "))
    }
}

/// Auto-detects CLI binaries across `PATH`, `/opt/homebrew/bin`, `/usr/local/bin`, `/usr/bin`.
#[must_use]
pub fn detect_cli_binary(tool: &str) -> Option<PathBuf> {
    let extra_dirs = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"];
    if let Some(path_env) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_env) {
            let candidate = dir.join(tool);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    for dir in extra_dirs {
        let candidate = Path::new(dir).join(tool);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Builds a safe, shell-free dump command with an RAII `0600` secret file when needed.
pub fn prepare_dump_command(
    config: &DataSourceConfig,
    password: Option<&SecretString>,
    output_path: &Path,
) -> Result<PreparedCliCommand> {
    let out_str = output_path.to_string_lossy().into_owned();
    match config.dialect {
        DialectId::PostgreSql => {
            let program = detect_cli_binary("pg_dump").unwrap_or_else(|| PathBuf::from("pg_dump"));
            let host = config.host.as_deref().unwrap_or("127.0.0.1");
            let port = config.port.unwrap_or(5432);
            let user = config.username.as_deref().unwrap_or("postgres");
            let db = config.database.as_deref().unwrap_or("postgres");
            let args = vec![
                "-h".into(),
                host.into(),
                "-p".into(),
                port.to_string(),
                "-U".into(),
                user.into(),
                "-d".into(),
                db.into(),
                "-f".into(),
                out_str,
            ];
            let mut env_vars = Vec::new();
            let secret_file = if let Some(pw) = password {
                let mut content = format!("{host}:{port}:{db}:{user}:{}\n", pw.expose());
                let file = write_secure_temp_file(&content)?;
                content.zeroize();
                env_vars.push((
                    "PGPASSFILE".into(),
                    file.path().to_string_lossy().into_owned(),
                ));
                Some(file)
            } else {
                None
            };
            Ok(PreparedCliCommand {
                program,
                args,
                env_vars,
                _secret_file: secret_file,
            })
        }
        DialectId::MySql | DialectId::MariaDb => {
            let program =
                detect_cli_binary("mysqldump").unwrap_or_else(|| PathBuf::from("mysqldump"));
            let host = config.host.as_deref().unwrap_or("127.0.0.1");
            let port = config.port.unwrap_or(3306);
            let user = config.username.as_deref().unwrap_or("root");
            let db = config.database.as_deref().unwrap_or("");
            let mut args = Vec::new();
            let secret_file = if let Some(pw) = password {
                let mut content = format!(
                    "[client]\nhost={host}\nport={port}\nuser={user}\npassword={}\n",
                    pw.expose()
                );
                let file = write_secure_temp_file(&content)?;
                content.zeroize();
                args.push(format!("--defaults-extra-file={}", file.path().display()));
                Some(file)
            } else {
                args.extend([
                    "-h".into(),
                    host.into(),
                    "-P".into(),
                    port.to_string(),
                    "-u".into(),
                    user.into(),
                ]);
                None
            };
            args.extend(["--result-file".into(), out_str, db.into()]);
            Ok(PreparedCliCommand {
                program,
                args,
                env_vars: Vec::new(),
                _secret_file: secret_file,
            })
        }
        DialectId::Sqlite => {
            let program = detect_cli_binary("sqlite3").unwrap_or_else(|| PathBuf::from("sqlite3"));
            let db_path = config.file_path.as_deref().unwrap_or("");
            Ok(PreparedCliCommand {
                program,
                args: vec![db_path.into(), ".dump".into()],
                env_vars: Vec::new(),
                _secret_file: None,
            })
        }
        other => Err(AppError::config(format!(
            "Native CLI dump is not configured for {}",
            other.display_name()
        ))),
    }
}

/// Exports every introspected object in `ds_id` into a Git-friendly DDL folder tree (`P5-16`).
pub fn dump_catalog_to_sql_folder(
    catalog: &CatalogStore,
    ds_id: DataSourceId,
    output_dir: &Path,
) -> Result<usize> {
    let schemas = catalog.list_schemas(ds_id)?;
    let mut written = 0usize;
    for schema in schemas {
        let objects = catalog.list_objects(ds_id, Some(&schema.schema_name), None, 10_000)?;
        for obj in objects {
            let Some(detail) = catalog.get_table_detail(obj.id)? else {
                continue;
            };
            let subdir = match detail.object.kind {
                ObjectKind::Table => "tables",
                ObjectKind::View | ObjectKind::MaterializedView => "views",
                ObjectKind::Function | ObjectKind::Procedure => "routines",
                ObjectKind::Trigger => "triggers",
                _ => "objects",
            };
            let dir = output_dir
                .join(sanitize_filename(&schema.schema_name))
                .join(subdir);
            std::fs::create_dir_all(&dir)
                .map_err(|e| AppError::storage(format!("mkdir DDL folder: {e}")))?;
            let path = dir.join(format!("{}.sql", sanitize_filename(&detail.object.name)));
            let ddl = detail.object.ddl_source.unwrap_or_else(|| {
                let cols: Vec<String> = detail
                    .columns
                    .iter()
                    .map(|c| format!("    {} {}", c.name, c.data_type))
                    .collect();
                format!(
                    "CREATE TABLE {}.{} (\n{}\n);\n",
                    detail.object.schema_name,
                    detail.object.name,
                    cols.join(",\n")
                )
            });
            std::fs::write(&path, ddl)
                .map_err(|e| AppError::storage(format!("write DDL {}: {e}", path.display())))?;
            written += 1;
        }
    }
    Ok(written)
}

fn write_secure_temp_file(content: &str) -> Result<NamedTempFile> {
    let mut file = NamedTempFile::new()
        .map_err(|e| AppError::storage(format!("create temp secret file: {e}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o600))
            .map_err(|e| AppError::storage(format!("chmod 0600 temp file: {e}")))?;
    }
    file.write_all(content.as_bytes())
        .map_err(|e| AppError::storage(format!("write temp secret file: {e}")))?;
    Ok(file)
}

fn sanitize_filename(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_puts_password_in_cli_args_and_uses_0600_temp_file() {
        let mut cfg = DataSourceConfig::new("pg", DialectId::PostgreSql);
        cfg.host = Some("db.local".into());
        cfg.database = Some("app".into());
        cfg.username = Some("admin".into());
        let pw = SecretString::new("top-secret-pw");

        let cmd = prepare_dump_command(&cfg, Some(&pw), Path::new("/tmp/out.sql")).unwrap();
        let preview = cmd.preview_line();
        assert!(!preview.contains("top-secret-pw"));
        assert!(cmd.args.iter().all(|a| !a.contains("top-secret-pw")));
        assert!(cmd.env_vars.iter().any(|(k, _)| k == "PGPASSFILE"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let (_, path) = cmd
                .env_vars
                .iter()
                .find(|(k, _)| k == "PGPASSFILE")
                .unwrap();
            let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
