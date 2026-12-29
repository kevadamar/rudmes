//! Safe Native CLI Dump/Restore Wrapper (`P5-07`) & `DumpToSqlDataSource` (`P5-16`).
//!
//! Security rules enforced structurally:
//! - Direct `Command::args` execution (never `sh -c`!).
//! - Password NEVER passed on CLI args — written to an RAII `0600` temp file
//!   (`PGPASSFILE` / MySQL `--defaults-extra-file`) that is zeroed & deleted on drop.
//! - Supports SSH-tunneled endpoints, per-schema/per-table filtering, zero-lock
//!   `--single-transaction` on MySQL, and cancellable async execution.

use rudmes_core::{
    AppError, DataSourceConfig, DataSourceId, DialectId, ObjectKind, Result, SecretString,
};
use rudmes_storage::CatalogStore;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::NamedTempFile;
use tokio::io::AsyncBufReadExt;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroize;

/// Selected backend engine for dumping a database/schema/table to `.sql`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DumpEngine {
    /// Pure-Rust streaming SQL dumper (works without external CLI tools, zero table locks).
    #[default]
    BuiltInSql,
    /// Native vendor CLI binary (`mysqldump`, `pg_dump`, `sqlite3`).
    NativeCli,
}

impl DumpEngine {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::BuiltInSql => "Built-in SQL (No CLI Needed)",
            Self::NativeCli => "Native CLI (mysqldump / pg_dump / sqlite3)",
        }
    }
}

/// What content to emit into the `.sql` dump file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DumpContentMode {
    #[default]
    StructureAndData,
    StructureOnly,
    DataOnly,
}

impl DumpContentMode {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::StructureAndData => "Structure + Data",
            Self::StructureOnly => "Structure Only (DDL)",
            Self::DataOnly => "Data Only (INSERT)",
        }
    }

    #[must_use]
    pub const fn include_structure(self) -> bool {
        matches!(self, Self::StructureAndData | Self::StructureOnly)
    }

    #[must_use]
    pub const fn include_data(self) -> bool {
        matches!(self, Self::StructureAndData | Self::DataOnly)
    }
}

/// Full configuration for exporting a database, schema, or table subset to `.sql`.
#[derive(Debug, Clone)]
pub struct SqlDumpOptions {
    pub engine: DumpEngine,
    /// Target schema/database name (`None` falls back to `config.database` or dialect default).
    pub schema: Option<String>,
    /// Specific table names to dump (empty = all tables in the target schema).
    pub tables: Vec<String>,
    pub mode: DumpContentMode,
    /// Use consistent read-only snapshot (`--single-transaction` / `REPEATABLE READ`) with zero table locks.
    pub single_transaction: bool,
    pub drop_table_if_exists: bool,
    /// Emit multi-row INSERTs (`100` rows/statement) for compact files & fast restore.
    pub multi_row_insert: bool,
    pub disable_fk_checks: bool,
    pub include_views: bool,
    pub include_routines: bool,
    /// Optional per-table row cap (useful for sampling Production schemas safely).
    pub row_limit_per_table: Option<u64>,
    /// Optional manual override path for `mysqldump` / `pg_dump` / `sqlite3`.
    pub custom_cli_path: Option<String>,
    pub output_path: PathBuf,
}

impl SqlDumpOptions {
    #[must_use]
    pub fn default_for(
        config: &DataSourceConfig,
        schema: Option<String>,
        tables: Vec<String>,
        output_path: PathBuf,
    ) -> Self {
        Self {
            engine: DumpEngine::BuiltInSql,
            schema: schema.or_else(|| config.database.clone()),
            tables,
            mode: DumpContentMode::StructureAndData,
            single_transaction: true,
            drop_table_if_exists: true,
            multi_row_insert: true,
            disable_fk_checks: true,
            include_views: true,
            include_routines: false,
            row_limit_per_table: None,
            custom_cli_path: None,
            output_path,
        }
    }
}

/// Real-time progress snapshot emitted during a SQL dump.
#[derive(Debug, Clone)]
pub struct DumpProgress {
    pub stage: String,
    pub current_table: Option<String>,
    pub table_index: usize,
    pub total_tables: usize,
    pub rows_written: u64,
    pub bytes_written: u64,
    pub elapsed_ms: f64,
    pub done: bool,
    pub cancelled: bool,
    pub error: Option<String>,
    pub output_path: PathBuf,
}

/// Prepared native dump command safe to display and execute via `std::process::Command`.
#[derive(Debug)]
pub struct PreparedCliCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env_vars: Vec<(String, String)>,
    /// Whether `stdout` should be redirected to the output file (e.g. `sqlite3 <db> .dump`).
    pub capture_stdout_to_file: bool,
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

/// Returns the vendor CLI binary name for `dialect`, if a native dumper exists.
#[must_use]
pub const fn cli_tool_name(dialect: DialectId) -> Option<&'static str> {
    match dialect {
        DialectId::PostgreSql | DialectId::CockroachDb | DialectId::Greenplum => Some("pg_dump"),
        DialectId::MySql | DialectId::MariaDb | DialectId::TiDb => Some("mysqldump"),
        DialectId::Sqlite => Some("sqlite3"),
        _ => None,
    }
}

/// Auto-detects CLI binaries across `PATH`, `/opt/homebrew/bin`, `/usr/local/bin`, `/usr/bin`.
#[must_use]
pub fn detect_cli_binary(tool: &str) -> Option<PathBuf> {
    let extra_dirs = [
        "/opt/homebrew/bin",
        "/opt/homebrew/opt/mysql-client/bin",
        "/opt/homebrew/opt/libpq/bin",
        "/usr/local/bin",
        "/usr/bin",
    ];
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
    let opts = SqlDumpOptions::default_for(config, None, Vec::new(), output_path.to_path_buf());
    let host = config.host.as_deref().unwrap_or("127.0.0.1");
    let port = config
        .port
        .or_else(|| config.dialect.default_port())
        .unwrap_or(0);
    prepare_dump_command_with_options(config, password, host, port, &opts)
}

/// Builds a safe, shell-free native CLI dump command supporting SSH-tunneled host/port,
/// per-schema/table selection, and zero-lock snapshot flags.
pub fn prepare_dump_command_with_options(
    config: &DataSourceConfig,
    password: Option<&SecretString>,
    effective_host: &str,
    effective_port: u16,
    options: &SqlDumpOptions,
) -> Result<PreparedCliCommand> {
    let out_str = options.output_path.to_string_lossy().into_owned();
    let custom_bin = options
        .custom_cli_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    match config.dialect {
        DialectId::PostgreSql | DialectId::CockroachDb | DialectId::Greenplum => {
            let program = custom_bin
                .or_else(|| detect_cli_binary("pg_dump"))
                .unwrap_or_else(|| PathBuf::from("pg_dump"));
            let port = if effective_port > 0 {
                effective_port
            } else {
                5432
            };
            let user = config.username.as_deref().unwrap_or("postgres");
            let db = config.database.as_deref().unwrap_or("postgres");
            let mut args = vec![
                "-h".into(),
                effective_host.into(),
                "-p".into(),
                port.to_string(),
                "-U".into(),
                user.into(),
                "-d".into(),
                db.into(),
                "--no-owner".into(),
                "--no-privileges".into(),
            ];
            match options.mode {
                DumpContentMode::StructureOnly => args.push("--schema-only".into()),
                DumpContentMode::DataOnly => args.push("--data-only".into()),
                DumpContentMode::StructureAndData => {}
            }
            if options.drop_table_if_exists && options.mode.include_structure() {
                args.push("--clean".into());
                args.push("--if-exists".into());
            }
            if options.mode.include_data() {
                if options.multi_row_insert {
                    args.push("--rows-per-insert=100".into());
                } else {
                    args.push("--inserts".into());
                }
            }
            if options.tables.is_empty() {
                if let Some(sc) = options
                    .schema
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && *s != db)
                {
                    args.push("--schema".into());
                    args.push(sc.to_string());
                }
            } else {
                let sc_prefix = options
                    .schema
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                for tbl in &options.tables {
                    args.push("-t".into());
                    if let Some(sc) = sc_prefix {
                        args.push(format!("{sc}.{tbl}"));
                    } else {
                        args.push(tbl.clone());
                    }
                }
            }
            args.extend(["-f".into(), out_str]);

            let mut env_vars = Vec::new();
            let secret_file = if let Some(pw) = password {
                let mut content = format!("{effective_host}:{port}:{db}:{user}:{}\n", pw.expose());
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
                capture_stdout_to_file: false,
                _secret_file: secret_file,
            })
        }
        DialectId::MySql | DialectId::MariaDb | DialectId::TiDb => {
            let program = custom_bin
                .or_else(|| detect_cli_binary("mysqldump"))
                .unwrap_or_else(|| PathBuf::from("mysqldump"));
            let port = if effective_port > 0 {
                effective_port
            } else {
                3306
            };
            let user = config.username.as_deref().unwrap_or("root");
            let db = options
                .schema
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or(config.database.as_deref())
                .unwrap_or("");
            if db.is_empty() {
                return Err(AppError::config(
                    "Select a target schema/database before running mysqldump",
                ));
            }

            let mut args = Vec::new();
            let secret_file = if let Some(pw) = password {
                let mut content = format!(
                    "[client]\nhost={effective_host}\nport={port}\nuser={user}\npassword={}\n",
                    pw.expose()
                );
                let file = write_secure_temp_file(&content)?;
                content.zeroize();
                args.push(format!("--defaults-extra-file={}", file.path().display()));
                Some(file)
            } else {
                args.extend([
                    "-h".into(),
                    effective_host.into(),
                    "-P".into(),
                    port.to_string(),
                    "-u".into(),
                    user.into(),
                ]);
                None
            };

            if options.single_transaction {
                args.extend([
                    "--single-transaction".into(),
                    "--quick".into(),
                    "--skip-lock-tables".into(),
                ]);
            }
            match options.mode {
                DumpContentMode::StructureOnly => args.push("--no-data".into()),
                DumpContentMode::DataOnly => args.push("--no-create-info".into()),
                DumpContentMode::StructureAndData => {}
            }
            if options.drop_table_if_exists {
                args.push("--add-drop-table".into());
            } else {
                args.push("--skip-add-drop-table".into());
            }
            if options.multi_row_insert {
                args.push("--extended-insert".into());
            } else {
                args.push("--skip-extended-insert".into());
            }
            if options.include_routines {
                args.extend(["--routines".into(), "--triggers".into()]);
            }
            args.extend(["--result-file".into(), out_str, db.to_string()]);
            for tbl in &options.tables {
                args.push(tbl.clone());
            }

            Ok(PreparedCliCommand {
                program,
                args,
                env_vars: Vec::new(),
                capture_stdout_to_file: false,
                _secret_file: secret_file,
            })
        }
        DialectId::Sqlite => {
            let program = custom_bin
                .or_else(|| detect_cli_binary("sqlite3"))
                .unwrap_or_else(|| PathBuf::from("sqlite3"));
            let db_path = config.file_path.as_deref().unwrap_or("");
            if db_path.is_empty() {
                return Err(AppError::config(
                    "SQLite data source has no file path configured",
                ));
            }
            let dump_cmd = if options.tables.is_empty() {
                ".dump".to_string()
            } else {
                format!(".dump {}", options.tables.join(" "))
            };
            Ok(PreparedCliCommand {
                program,
                args: vec![db_path.into(), dump_cmd],
                env_vars: Vec::new(),
                capture_stdout_to_file: true,
                _secret_file: None,
            })
        }
        other => Err(AppError::config(format!(
            "Native CLI dump is not configured for {} — use Built-in SQL dumper instead",
            other.display_name()
        ))),
    }
}

/// Executes a prepared native CLI dump command safely without a shell, streaming progress
/// and supporting immediate cancellation (`child.kill()`).
pub async fn run_cli_dump(
    cmd: PreparedCliCommand,
    output_path: PathBuf,
    cancel: CancellationToken,
    progress_tx: mpsc::Sender<DumpProgress>,
) -> Result<DumpProgress> {
    let start = Instant::now();
    if let Some(parent) = output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| AppError::storage(format!("Failed to create output directory: {e}")))?;
    }

    let mut command = Command::new(&cmd.program);
    command.args(&cmd.args);
    for (k, v) in &cmd.env_vars {
        command.env(k, v);
    }
    command.stderr(std::process::Stdio::piped());
    if cmd.capture_stdout_to_file {
        let out_file = std::fs::File::create(&output_path)
            .map_err(|e| AppError::storage(format!("Failed to create dump file: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&output_path, std::fs::Permissions::from_mode(0o600));
        }
        command.stdout(std::process::Stdio::from(out_file));
    } else {
        command.stdout(std::process::Stdio::null());
    }

    let mut child = command.spawn().map_err(|e| {
        AppError::config(format!(
            "Failed to launch '{}': {e} (install CLI or switch to Built-in SQL engine)",
            cmd.program.display()
        ))
    })?;

    let stderr_handle = child.stderr.take().map(|stderr| {
        tokio::spawn(async move {
            let mut lines = tokio::io::BufReader::new(stderr).lines();
            let mut collected = Vec::new();
            while let Ok(Some(line)) = lines.next_line().await {
                if collected.len() < 32 {
                    collected.push(line);
                }
            }
            collected.join("\n")
        })
    });

    let tool_label = cmd
        .program
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "cli".to_string());

    let mut tick = tokio::time::interval(Duration::from_millis(250));
    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                let _ = std::fs::remove_file(&output_path);
                let prog = DumpProgress {
                    stage: format!("Cancelled {tool_label} dump"),
                    current_table: None,
                    table_index: 0,
                    total_tables: 0,
                    rows_written: 0,
                    bytes_written: 0,
                    elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
                    done: true,
                    cancelled: true,
                    error: Some("Dump cancelled by user".into()),
                    output_path,
                };
                let _ = progress_tx.send(prog.clone()).await;
                return Ok(prog);
            }
            status = child.wait() => {
                let status = status.map_err(|e| AppError::storage(format!("CLI wait error: {e}")))?;
                let stderr_text = match stderr_handle {
                    Some(h) => h.await.unwrap_or_default(),
                    None => String::new(),
                };
                let bytes = std::fs::metadata(&output_path).map(|m| m.len()).unwrap_or(0);
                #[cfg(unix)]
                if status.success() {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&output_path, std::fs::Permissions::from_mode(0o600));
                }
                let prog = if status.success() {
                    DumpProgress {
                        stage: format!("Completed {tool_label} dump"),
                        current_table: None,
                        table_index: 1,
                        total_tables: 1,
                        rows_written: 0,
                        bytes_written: bytes,
                        elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
                        done: true,
                        cancelled: false,
                        error: None,
                        output_path,
                    }
                } else {
                    let detail = if stderr_text.trim().is_empty() {
                        format!("{tool_label} exited with status {status}")
                    } else {
                        stderr_text.trim().to_string()
                    };
                    DumpProgress {
                        stage: format!("{tool_label} failed"),
                        current_table: None,
                        table_index: 0,
                        total_tables: 0,
                        rows_written: 0,
                        bytes_written: bytes,
                        elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
                        done: true,
                        cancelled: false,
                        error: Some(detail),
                        output_path,
                    }
                };
                let _ = progress_tx.send(prog.clone()).await;
                return Ok(prog);
            }
            _ = tick.tick() => {
                let bytes = std::fs::metadata(&output_path).map(|m| m.len()).unwrap_or(0);
                let _ = progress_tx
                    .try_send(DumpProgress {
                        stage: format!("Running {tool_label}…"),
                        current_table: None,
                        table_index: 0,
                        total_tables: 0,
                        rows_written: 0,
                        bytes_written: bytes,
                        elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
                        done: false,
                        cancelled: false,
                        error: None,
                        output_path: output_path.clone(),
                    });
            }
        }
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

    #[test]
    fn mysql_cli_dump_uses_ssh_endpoint_single_transaction_and_table_filter() {
        let mut cfg = DataSourceConfig::new("prod-mysql", DialectId::MySql);
        cfg.host = Some("10.0.1.50".into());
        cfg.port = Some(3306);
        cfg.database = Some("esb_main".into());
        cfg.username = Some("readonly".into());
        let pw = SecretString::new("mysql-secret-123");

        let mut opts = SqlDumpOptions::default_for(
            &cfg,
            Some("esb_main".into()),
            vec!["tr_saleshead".into(), "tr_salesmenu".into()],
            PathBuf::from("/tmp/esb_main.sql"),
        );
        opts.mode = DumpContentMode::StructureAndData;
        opts.single_transaction = true;

        let cmd =
            prepare_dump_command_with_options(&cfg, Some(&pw), "127.0.0.1", 55123, &opts).unwrap();
        let preview = cmd.preview_line();
        assert!(!preview.contains("mysql-secret-123"));
        assert!(cmd.args.iter().any(|a| a == "--single-transaction"));
        assert!(cmd.args.iter().any(|a| a == "--quick"));
        assert!(cmd.args.iter().any(|a| a == "--skip-lock-tables"));
        assert!(cmd.args.iter().any(|a| a == "tr_saleshead"));
        assert!(cmd.args.iter().any(|a| a == "tr_salesmenu"));
        assert!(
            cmd.args
                .iter()
                .any(|a| a.starts_with("--defaults-extra-file="))
        );
    }
}
