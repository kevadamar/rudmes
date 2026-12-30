//! Lazy on-demand `ConnectionManager` with idle reaper, Read-Only guard,
//! SSH tunnel lifecycle management, and transaction-safe fault isolation.

use crate::readonly::is_mutating_sql;
use crate::state::{SessionState, SessionStateMachine, transaction_broken_error};
use crate::traits::{
    ConnectContext, DatabaseDriver, DiagnosticsReport, DriverRegistry, QueryBatch, QueryResult,
    SessionHandle,
};
use parking_lot::Mutex;
use rudmes_core::{
    AppError, DataSourceConfig, DataSourceId, DialectId, ErrorCode, Result, SqlValue,
};
use rudmes_crypto::SecretStore;
use rudmes_ssh::{HostKeyPromptFn, SshTunnel, SshTunnelParams};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Unique handle identifying one open session inside [`ConnectionManager`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionId(u64);

impl SessionId {
    #[must_use]
    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

/// Lightweight snapshot of a managed session for the Services panel & quit guard.
#[derive(Debug, Clone)]
pub struct SessionSnapshot {
    pub ds_id: DataSourceId,
    pub ds_name: String,
    pub state: SessionState,
    pub in_transaction: bool,
    pub read_only: bool,
    pub last_error: Option<String>,
}

/// Live managed session wrapping a driver handle, optional SSH tunnel, and state machine.
pub struct ManagedSession {
    pub id: SessionId,
    pub config: DataSourceConfig,
    handle: Option<Arc<dyn SessionHandle>>,
    tunnel: Option<SshTunnel>,
    state: SessionStateMachine,
    applied_timeout_secs: Option<u64>,
    active_schema_sql: Option<String>,
    last_used: Instant,
}

impl std::fmt::Debug for ManagedSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManagedSession")
            .field("id", &self.id)
            .field("ds_id", &self.config.id)
            .field("state", &self.state.state())
            .finish_non_exhaustive()
    }
}

impl ManagedSession {
    #[must_use]
    pub const fn state(&self) -> SessionState {
        self.state.state()
    }

    #[must_use]
    pub fn last_error(&self) -> Option<&str> {
        self.state.last_error()
    }

    #[must_use]
    pub fn session_handle(&self) -> Option<Arc<dyn SessionHandle>> {
        self.handle.clone()
    }
}

/// Resolved connection endpoint & credentials for executing external CLI dump tools
/// (`mysqldump`, `pg_dump`, `sqlite3`) safely through an existing or temporary SSH tunnel.
pub struct CliDumpEndpoint {
    pub effective_host: String,
    pub effective_port: u16,
    pub password: Option<rudmes_core::SecretString>,
    tunnel: Option<SshTunnel>,
}

impl std::fmt::Debug for CliDumpEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CliDumpEndpoint")
            .field("effective_host", &self.effective_host)
            .field("effective_port", &self.effective_port)
            .field("has_password", &self.password.is_some())
            .field("owned_tunnel", &self.tunnel.is_some())
            .finish()
    }
}

impl CliDumpEndpoint {
    /// Cleanly closes any temporary SSH tunnel opened exclusively for this CLI dump.
    pub async fn close(self) {
        if let Some(t) = self.tunnel {
            t.close().await;
        }
    }
}

/// Short-lived read-only session dedicated to background catalog introspection or SQL dump
/// so background reads never block or collide with the interactive SQL Console session.
pub struct EphemeralSession {
    handle: Arc<dyn SessionHandle>,
    tunnel: Option<SshTunnel>,
    owned: bool,
}

impl std::fmt::Debug for EphemeralSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EphemeralSession")
            .field("owned", &self.owned)
            .finish_non_exhaustive()
    }
}

impl EphemeralSession {
    #[must_use]
    pub fn handle(&self) -> &dyn SessionHandle {
        self.handle.as_ref()
    }

    /// Cleanly disconnects an owned ephemeral metadata connection (no-op for shared embedded handles).
    pub async fn close(self) {
        if self.owned {
            let _ = self.handle.close().await;
            if let Some(t) = self.tunnel {
                t.close().await;
            }
        }
    }
}

/// RAII guard ensuring `SessionState::Executing` ALWAYS transitions back to `Ready`
/// or `InTransaction` even if an async query future is dropped/cancelled mid-flight.
struct ExecuteGuard {
    sessions: Arc<Mutex<HashMap<DataSourceId, ManagedSession>>>,
    ds_id: DataSourceId,
    handle: Arc<dyn SessionHandle>,
    completed: bool,
}

impl Drop for ExecuteGuard {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        let mut map = self.sessions.lock();
        if let Some(s) = map.get_mut(&self.ds_id) {
            s.last_used = Instant::now();
            if !self.handle.is_alive() {
                let _ = s
                    .state
                    .on_connection_lost("connection dropped or cancelled during query");
            } else {
                s.state.finish_execute();
            }
        }
    }
}

/// Coordinates lazy sessions, credentials, SSH tunnels, and idle auto-disconnect.
pub struct ConnectionManager {
    registry: Arc<DriverRegistry>,
    secrets: Arc<dyn SecretStore>,
    sessions: Arc<Mutex<HashMap<DataSourceId, ManagedSession>>>,
    next_id: Arc<Mutex<u64>>,
    default_host_key_prompt: Arc<Mutex<Option<HostKeyPromptFn>>>,
}

impl std::fmt::Debug for ConnectionManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionManager")
            .field("open_sessions", &self.sessions.lock().len())
            .finish_non_exhaustive()
    }
}

impl ConnectionManager {
    #[must_use]
    pub fn new(registry: Arc<DriverRegistry>, secrets: Arc<dyn SecretStore>) -> Self {
        Self {
            registry,
            secrets,
            sessions: Arc::new(Mutex::new(HashMap::new())),
            next_id: Arc::new(Mutex::new(1)),
            default_host_key_prompt: Arc::new(Mutex::new(None)),
        }
    }

    /// Registers a fallback interactive SSH TOFU prompt (default is `None` = fail-closed).
    pub fn set_default_host_key_prompt(&self, prompt: HostKeyPromptFn) {
        *self.default_host_key_prompt.lock() = Some(prompt);
    }

    /// Number of currently live (connected or in-transaction) sessions.
    #[must_use]
    pub fn active_connection_count(&self) -> usize {
        self.sessions
            .lock()
            .values()
            .filter(|s| {
                matches!(
                    s.state.state(),
                    SessionState::Ready | SessionState::Executing | SessionState::InTransaction
                )
            })
            .count()
    }

    /// Returns snapshots of all sessions for the Services panel and Graceful Shutdown guard.
    #[must_use]
    pub fn session_snapshots(&self) -> Vec<SessionSnapshot> {
        self.sessions
            .lock()
            .values()
            .map(|s| SessionSnapshot {
                ds_id: s.config.id,
                ds_name: s.config.name.clone(),
                state: s.state.state(),
                in_transaction: s.state.is_in_transaction(),
                read_only: s.config.read_only,
                last_error: s.state.last_error().map(str::to_string),
            })
            .collect()
    }

    /// Returns `true` if any open session has an uncommitted manual transaction.
    #[must_use]
    pub fn has_uncommitted_transactions(&self) -> bool {
        self.sessions
            .lock()
            .values()
            .any(|s| s.state.is_in_transaction())
    }

    /// Sends server-side cancellation for an active query without closing the session (`Cmd+F2`).
    pub async fn cancel_query(&self, ds_id: DataSourceId) -> Result<()> {
        let cancel_handle = {
            let map = self.sessions.lock();
            map.get(&ds_id)
                .and_then(|s| s.handle.as_ref().map(|h| h.cancel_handle()))
        };
        if let Some(cancel) = cancel_handle {
            cancel.cancel().await
        } else {
            Ok(())
        }
    }

    /// Escalated Tier-2 force stop: issues server-side `force_kill` (e.g. `KILL CONNECTION`),
    /// drops the stuck transport, and resets the session cleanly.
    ///
    /// **Transaction Safety:** If the session had an active manual transaction, it transitions
    /// to [`SessionState::Broken`] (never silently reconnecting) and returns `Ok(true)`.
    /// Returns `Ok(false)` when an auto-commit session was cleanly reset.
    pub async fn force_interrupt(&self, ds_id: DataSourceId) -> Result<bool> {
        let (cancel_handle, handle_to_close, tunnel_to_close, was_in_tx) = {
            let mut map = self.sessions.lock();
            let Some(existing) = map.get_mut(&ds_id) else {
                return Ok(false);
            };
            let cancel = existing.handle.as_ref().map(|h| h.cancel_handle());
            let in_tx = existing.state.is_in_transaction();
            if in_tx {
                let _ = existing
                    .state
                    .on_connection_lost("query force-interrupted while in manual transaction");
                let h = existing.handle.take();
                let t = existing.tunnel.take();
                (cancel, h, t, true)
            } else {
                let removed = map.remove(&ds_id);
                let (h, t) = removed
                    .map(|s| (s.handle, s.tunnel))
                    .unwrap_or((None, None));
                (cancel, h, t, false)
            }
        };

        if let Some(cancel) = cancel_handle {
            let _ = tokio::time::timeout(Duration::from_secs(3), cancel.force_kill()).await;
        }
        if let Some(h) = handle_to_close {
            let _ = tokio::time::timeout(Duration::from_secs(2), h.close()).await;
        }
        if let Some(t) = tunnel_to_close {
            let _ = tokio::time::timeout(Duration::from_secs(2), t.close()).await;
        }
        Ok(was_in_tx)
    }

    /// Returns the current lifecycle state for a data source (without connecting!).
    #[must_use]
    pub fn session_state(&self, ds_id: DataSourceId) -> SessionState {
        self.sessions
            .lock()
            .get(&ds_id)
            .map_or(SessionState::Disconnected, ManagedSession::state)
    }

    /// Lazily establishes a connection if none is open; refuses if session is `Broken`.
    pub async fn ensure_connected(
        &self,
        config: &DataSourceConfig,
        host_key_prompt: Option<HostKeyPromptFn>,
    ) -> Result<Arc<dyn SessionHandle>> {
        let mut stale_handle: Option<Arc<dyn SessionHandle>> = None;
        let mut stale_tunnel: Option<SshTunnel> = None;
        let mut preserved_schema_sql: Option<String> = None;
        {
            let mut map = self.sessions.lock();
            if let Some(existing) = map.get_mut(&config.id) {
                if existing.state.state() == SessionState::Broken {
                    return Err(transaction_broken_error());
                }
                let tunnel_ok = existing.tunnel.as_ref().is_none_or(|t| !t.is_closed());
                if tunnel_ok
                    && let Some(h) = &existing.handle
                    && h.is_alive()
                {
                    existing.last_used = Instant::now();
                    return Ok(h.clone());
                }
                // Dead transport or closed SSH tunnel: run state-machine rule before allowing reconnect!
                if !existing
                    .state
                    .on_connection_lost("underlying transport disconnected")
                {
                    return Err(transaction_broken_error());
                }
                if let Some(dead) = map.remove(&config.id) {
                    preserved_schema_sql = dead.active_schema_sql;
                    stale_handle = dead.handle;
                    stale_tunnel = dead.tunnel;
                }
            }
        }

        if let Some(h) = stale_handle {
            let _ = tokio::time::timeout(Duration::from_secs(2), h.close()).await;
        }
        if let Some(t) = stale_tunnel {
            let _ = tokio::time::timeout(Duration::from_secs(2), t.close()).await;
        }

        let (handle, tunnel) = self.open_raw(config, host_key_prompt).await?;

        if config.read_only {
            let _ = handle.set_read_only(true).await;
        }
        if let Some(ref schema_sql) = preserved_schema_sql {
            let _ = handle.execute(schema_sql, &[]).await;
        }

        let mut next = self.next_id.lock();
        let id = SessionId(*next);
        *next += 1;

        let mut sm = SessionStateMachine::new();
        sm.mark_connected();

        let session = ManagedSession {
            id,
            config: config.clone(),
            handle: Some(handle.clone()),
            tunnel,
            state: sm,
            applied_timeout_secs: None,
            active_schema_sql: preserved_schema_sql,
            last_used: Instant::now(),
        };

        self.sessions.lock().insert(config.id, session);
        Ok(handle)
    }

    /// Opens an isolated, short-lived, read-only session for background catalog
    /// introspection so metadata reads never contend with the user's SQL Console
    /// session (`Session is currently busy`) or manual transactions.
    ///
    /// Embedded file databases (`SQLite`, `DuckDB`) share the managed handle to avoid
    /// file-lock conflicts; network databases reuse any open SSH tunnel's local port
    /// and disconnect cleanly when [`EphemeralSession::close`] is called.
    pub async fn open_metadata_session(
        &self,
        config: &DataSourceConfig,
    ) -> Result<EphemeralSession> {
        if matches!(config.dialect, DialectId::Sqlite | DialectId::DuckDb) {
            let handle = self.ensure_connected(config, None).await?;
            return Ok(EphemeralSession {
                handle,
                tunnel: None,
                owned: false,
            });
        }

        // Reuse an already-open SSH tunnel for this DS (multiplexed over local TCP port)
        // to avoid an unnecessary second SSH bastion handshake.
        let existing_tunnel_addr = self
            .sessions
            .lock()
            .get(&config.id)
            .and_then(|s| s.tunnel.as_ref().filter(|t| !t.is_closed()))
            .map(SshTunnel::local_addr);

        let (handle, tunnel) = if let Some(addr) = existing_tunnel_addr {
            let password = match &config.secret_key_id {
                Some(key_id) => self.secrets.get_secret(key_id)?,
                None => None,
            };
            let driver = self.registry.get(config.dialect)?;
            let ctx = ConnectContext {
                config: config.clone(),
                password,
                ssh_secret: None,
                effective_host: addr.ip().to_string(),
                effective_port: addr.port(),
                host_key_prompt: None,
            };
            let handle = driver.connect(ctx).await?;
            (handle, None)
        } else {
            self.open_raw(config, None).await?
        };

        let _ = handle.set_read_only(true).await;
        // Apply strict server-side circuit-breaker timeouts on ephemeral metadata sessions so
        // introspection can NEVER hang, hold MVCC snapshots, or block Production DDL locks.
        match config.dialect {
            DialectId::MySql | DialectId::MariaDb | DialectId::TiDb | DialectId::SingleStore => {
                let _ = handle
                    .execute("SET SESSION MAX_EXECUTION_TIME = 15000", &[])
                    .await;
                let _ = handle
                    .execute(
                        "SET SESSION TRANSACTION ISOLATION LEVEL READ UNCOMMITTED",
                        &[],
                    )
                    .await;
            }
            DialectId::PostgreSql
            | DialectId::CockroachDb
            | DialectId::Greenplum
            | DialectId::Redshift => {
                let _ = handle
                    .execute("SET SESSION statement_timeout = '15s'", &[])
                    .await;
                let _ = handle.execute("SET SESSION lock_timeout = '3s'", &[]).await;
            }
            _ => {}
        }
        Ok(EphemeralSession {
            handle,
            tunnel,
            owned: true,
        })
    }

    /// Opens an isolated read-only session for streaming SQL database dumps without the short
    /// 15-second metadata timeout, so large tables dump cleanly without locking Production or
    /// blocking the interactive SQL Console session.
    pub async fn open_dump_session(&self, config: &DataSourceConfig) -> Result<EphemeralSession> {
        if matches!(config.dialect, DialectId::Sqlite | DialectId::DuckDb) {
            let handle = self.ensure_connected(config, None).await?;
            return Ok(EphemeralSession {
                handle,
                tunnel: None,
                owned: false,
            });
        }

        let existing_tunnel_addr = self
            .sessions
            .lock()
            .get(&config.id)
            .and_then(|s| s.tunnel.as_ref().filter(|t| !t.is_closed()))
            .map(SshTunnel::local_addr);

        let (handle, tunnel) = if let Some(addr) = existing_tunnel_addr {
            let password = match &config.secret_key_id {
                Some(key_id) => self.secrets.get_secret(key_id)?,
                None => None,
            };
            let driver = self.registry.get(config.dialect)?;
            let ctx = ConnectContext {
                config: config.clone(),
                password,
                ssh_secret: None,
                effective_host: addr.ip().to_string(),
                effective_port: addr.port(),
                host_key_prompt: None,
            };
            let handle = driver.connect(ctx).await?;
            (handle, None)
        } else {
            self.open_raw(config, None).await?
        };

        let _ = handle.set_read_only(true).await;
        if matches!(
            config.dialect,
            DialectId::PostgreSql
                | DialectId::CockroachDb
                | DialectId::Greenplum
                | DialectId::Redshift
        ) {
            let _ = handle.execute("SET SESSION lock_timeout = '5s'", &[]).await;
        }
        Ok(EphemeralSession {
            handle,
            tunnel,
            owned: true,
        })
    }

    /// Resolves host, port (opening/reusing an SSH tunnel when enabled), and Keychain/Vault
    /// password for safe native CLI dump tools (`mysqldump`, `pg_dump`, `sqlite3`).
    pub async fn prepare_cli_endpoint(&self, config: &DataSourceConfig) -> Result<CliDumpEndpoint> {
        let password = match &config.secret_key_id {
            Some(key_id) => self.secrets.get_secret(key_id)?,
            None => None,
        };
        let mut effective_host = config
            .host
            .clone()
            .unwrap_or_else(|| "127.0.0.1".to_string());
        let mut effective_port = config
            .port
            .or_else(|| config.dialect.default_port())
            .unwrap_or(0);

        let existing_tunnel_addr = self
            .sessions
            .lock()
            .get(&config.id)
            .and_then(|s| s.tunnel.as_ref().filter(|t| !t.is_closed()))
            .map(SshTunnel::local_addr);

        let tunnel = if let Some(addr) = existing_tunnel_addr {
            effective_host = addr.ip().to_string();
            effective_port = addr.port();
            None
        } else if let Some(ssh) = &config.ssh
            && ssh.enabled
        {
            let ssh_secret = match ssh.secret_key_id.as_ref() {
                Some(key_id) => self.secrets.get_secret(key_id)?,
                None => None,
            };
            let host_key_prompt = self.default_host_key_prompt.lock().clone();
            let t = SshTunnel::open(SshTunnelParams {
                config: ssh.clone(),
                secret: ssh_secret,
                target_host: effective_host.clone(),
                target_port: effective_port,
                known_hosts_path: None,
                host_key_prompt,
            })
            .await?;
            let addr = t.local_addr();
            effective_host = addr.ip().to_string();
            effective_port = addr.port();
            Some(t)
        } else {
            None
        };

        Ok(CliDumpEndpoint {
            effective_host,
            effective_port,
            password,
            tunnel,
        })
    }

    /// Tests connectivity on a temporary session and immediately closes it.
    pub async fn test_connection(
        &self,
        config: &DataSourceConfig,
        password_override: Option<rudmes_core::SecretString>,
        ssh_secret_override: Option<rudmes_core::SecretString>,
        host_key_prompt: Option<HostKeyPromptFn>,
    ) -> Result<DiagnosticsReport> {
        let password = match password_override {
            Some(pw) => Some(pw),
            None => match &config.secret_key_id {
                Some(key_id) => self.secrets.get_secret(key_id)?,
                None => None,
            },
        };
        let ssh_secret = match ssh_secret_override {
            Some(pw) => Some(pw),
            None => match config.ssh.as_ref().and_then(|s| s.secret_key_id.as_ref()) {
                Some(key_id) => self.secrets.get_secret(key_id)?,
                None => None,
            },
        };
        let (handle, tunnel) = self
            .open_raw_with_secrets(config, password, ssh_secret, host_key_prompt)
            .await?;
        let report = handle.ping().await;
        let _ = handle.close().await;
        if let Some(t) = tunnel {
            t.close().await;
        }
        report
    }

    /// Executes SQL with Read-Only guard, transaction-safe disconnect enforcement,
    /// and transparent single-retry reconnect for stale idle Auto-Commit sessions.
    pub async fn execute_sql(
        &self,
        config: &DataSourceConfig,
        sql: &str,
        params: &[SqlValue],
        host_key_prompt: Option<HostKeyPromptFn>,
    ) -> Result<QueryResult> {
        if config.read_only && is_mutating_sql(sql) {
            return Err(AppError::new(
                ErrorCode::ReadOnlyGuard,
                "Blocked mutating SQL on a Read-Only data source",
            )
            .with_remediation(
                "Disable Read-Only mode in Data Source Options if you intend to modify data.",
            ));
        }

        for attempt in 0..2 {
            let handle = self
                .ensure_connected(config, host_key_prompt.clone())
                .await?;

            let was_in_tx = {
                let mut map = self.sessions.lock();
                if let Some(s) = map.get_mut(&config.id) {
                    let in_tx = s.state.is_in_transaction();
                    s.state.begin_execute()?;
                    s.last_used = Instant::now();
                    in_tx
                } else {
                    false
                }
            };
            let mut guard = ExecuteGuard {
                sessions: self.sessions.clone(),
                ds_id: config.id,
                handle: handle.clone(),
                completed: false,
            };

            let result = handle.execute(sql, params).await;

            let mut should_retry = false;
            let mut force_tx_broken = false;
            {
                let mut map = self.sessions.lock();
                if let Some(s) = map.get_mut(&config.id) {
                    s.last_used = Instant::now();
                    match &result {
                        Ok(_) => {
                            s.state.finish_execute();
                            if let Some(schema_sql) = extract_active_schema_sql(config.dialect, sql)
                            {
                                s.active_schema_sql = Some(schema_sql);
                            }
                        }
                        Err(_) if !handle.is_alive() => {
                            let can_reconnect = s
                                .state
                                .on_connection_lost("connection dropped during query");
                            if !can_reconnect {
                                force_tx_broken = true;
                            } else if attempt == 0 && !was_in_tx {
                                should_retry = true;
                            }
                        }
                        Err(_) => s.state.finish_execute(),
                    }
                }
            }
            guard.completed = true;

            if force_tx_broken {
                return Err(transaction_broken_error());
            }
            if should_retry {
                tracing::info!(
                    ds = %config.name,
                    "stale auto-commit connection closed by server; reconnecting and retrying query once"
                );
                continue;
            }
            return result;
        }

        Err(AppError::new(
            ErrorCode::Connection,
            "Connection closed after reconnect attempt",
        ))
    }

    /// Streams SQL results over a bounded channel (`cap = 16`) using the data source's
    /// configured query timeout threshold.
    pub async fn execute_stream(
        &self,
        config: &DataSourceConfig,
        sql: &str,
        params: &[SqlValue],
        tx: tokio::sync::mpsc::Sender<Result<QueryBatch>>,
        host_key_prompt: Option<HostKeyPromptFn>,
    ) -> Result<()> {
        self.execute_stream_with_timeout(config, sql, params, None, tx, host_key_prompt)
            .await
    }

    /// Streams SQL results over a bounded channel (`cap = 16`), applying server-side
    /// execution timeout (`MAX_EXECUTION_TIME` / `statement_timeout`) when changed.
    ///
    /// **Stale-Connection Recovery:** If an **Auto-Commit** session fails with a closed
    /// transport *before* any rows are delivered (e.g. MySQL `wait_timeout` / NAT firewall
    /// drop / laptop sleep), `ConnectionManager` transparently reconnects once, restores the
    /// active `USE <db>` / `search_path` and timeout, and retries the statement seamlessly.
    /// Sessions inside a **Manual Transaction** never silently reconnect (`SessionState::Broken`).
    pub async fn execute_stream_with_timeout(
        &self,
        config: &DataSourceConfig,
        sql: &str,
        params: &[SqlValue],
        timeout_override_secs: Option<u64>,
        tx: tokio::sync::mpsc::Sender<Result<QueryBatch>>,
        host_key_prompt: Option<HostKeyPromptFn>,
    ) -> Result<()> {
        if config.read_only && is_mutating_sql(sql) {
            return Err(AppError::new(
                ErrorCode::ReadOnlyGuard,
                "Blocked mutating SQL on a Read-Only data source",
            ));
        }

        let target_timeout =
            timeout_override_secs.unwrap_or_else(|| config.effective_query_timeout_secs());

        for attempt in 0..2 {
            let handle = self
                .ensure_connected(config, host_key_prompt.clone())
                .await?;

            let (was_in_tx, needs_timeout_sync) = {
                let mut map = self.sessions.lock();
                if let Some(s) = map.get_mut(&config.id) {
                    let in_tx = s.state.is_in_transaction();
                    s.state.begin_execute()?;
                    s.last_used = Instant::now();
                    (in_tx, s.applied_timeout_secs != Some(target_timeout))
                } else {
                    (false, false)
                }
            };
            let mut guard = ExecuteGuard {
                sessions: self.sessions.clone(),
                ds_id: config.id,
                handle: handle.clone(),
                completed: false,
            };

            if needs_timeout_sync {
                Self::apply_server_query_timeout(config.dialect, handle.as_ref(), target_timeout)
                    .await;
                if !handle.is_alive() {
                    let can_reconnect = {
                        let mut map = self.sessions.lock();
                        map.get_mut(&config.id).is_none_or(|s| {
                            s.state.on_connection_lost(
                                "connection dropped while syncing query timeout",
                            )
                        })
                    };
                    guard.completed = true;
                    if !can_reconnect {
                        return Err(transaction_broken_error());
                    }
                    if attempt == 0 && !was_in_tx {
                        tracing::info!(
                            ds = %config.name,
                            "stale auto-commit connection detected before query; reconnecting"
                        );
                        continue;
                    }
                    return Err(AppError::new(
                        ErrorCode::Connection,
                        "Connection to the server was closed before executing query",
                    ));
                }
                if let Some(s) = self.sessions.lock().get_mut(&config.id) {
                    s.applied_timeout_secs = Some(target_timeout);
                }
            }

            let sent_any = std::sync::atomic::AtomicBool::new(false);
            let (inner_tx, mut inner_rx) = tokio::sync::mpsc::channel(16);
            let tx_fwd = tx.clone();
            let forward = async {
                while let Some(item) = inner_rx.recv().await {
                    sent_any.store(true, std::sync::atomic::Ordering::Relaxed);
                    if tx_fwd.send(item).await.is_err() {
                        break;
                    }
                }
            };
            let (result, ()) = tokio::join!(handle.execute_stream(sql, params, inner_tx), forward);

            let mut should_retry = false;
            let mut force_tx_broken = false;
            {
                let mut map = self.sessions.lock();
                if let Some(s) = map.get_mut(&config.id) {
                    s.last_used = Instant::now();
                    match &result {
                        Ok(()) => {
                            s.state.finish_execute();
                            if let Some(schema_sql) = extract_active_schema_sql(config.dialect, sql)
                            {
                                s.active_schema_sql = Some(schema_sql);
                            }
                        }
                        Err(_) if !handle.is_alive() => {
                            let can_reconnect = s
                                .state
                                .on_connection_lost("connection dropped during streaming query");
                            if !can_reconnect {
                                force_tx_broken = true;
                            } else if attempt == 0
                                && !was_in_tx
                                && !sent_any.load(std::sync::atomic::Ordering::Relaxed)
                            {
                                should_retry = true;
                            }
                        }
                        Err(_) => s.state.finish_execute(),
                    }
                }
            }
            guard.completed = true;

            if force_tx_broken {
                return Err(transaction_broken_error());
            }
            if should_retry {
                tracing::info!(
                    ds = %config.name,
                    "stale auto-commit connection closed by server; reconnecting and retrying query once"
                );
                continue;
            }
            return result;
        }

        Err(AppError::new(
            ErrorCode::Connection,
            "Connection closed after reconnect attempt",
        ))
    }

    /// Begins a manual transaction on the data source session.
    pub async fn begin_transaction(&self, config: &DataSourceConfig) -> Result<()> {
        let handle = self.ensure_connected(config, None).await?;
        handle.begin_transaction().await?;
        if let Some(s) = self.sessions.lock().get_mut(&config.id) {
            s.state.enter_transaction()?;
        }
        Ok(())
    }

    /// Commits an active manual transaction.
    pub async fn commit(&self, ds_id: DataSourceId) -> Result<()> {
        let handle = self.existing_handle(ds_id)?;
        handle.commit().await?;
        if let Some(s) = self.sessions.lock().get_mut(&ds_id) {
            s.state.end_transaction();
        }
        Ok(())
    }

    /// Rolls back an active manual transaction.
    pub async fn rollback(&self, ds_id: DataSourceId) -> Result<()> {
        let handle = self.existing_handle(ds_id)?;
        handle.rollback().await?;
        if let Some(s) = self.sessions.lock().get_mut(&ds_id) {
            s.state.end_transaction();
        }
        Ok(())
    }

    /// Acknowledges a `Broken` manual transaction state so the user can reconnect.
    pub fn acknowledge_broken_session(&self, ds_id: DataSourceId) {
        let removed = self.sessions.lock().remove(&ds_id);
        drop(removed);
    }

    /// Closes any idle sessions exceeding their configured `idle_timeout_secs`.
    /// Never reaps a session that currently holds an active manual transaction!
    pub async fn reap_idle_sessions(&self) -> usize {
        let now = Instant::now();
        type ExpiredSession = (
            DataSourceId,
            Option<Arc<dyn SessionHandle>>,
            Option<SshTunnel>,
        );
        let to_close: Vec<ExpiredSession> = {
            let mut map = self.sessions.lock();
            let expired: Vec<DataSourceId> = map
                .iter()
                .filter(|(_, s)| {
                    s.config.idle_timeout_secs > 0
                        && s.state.state() == SessionState::Ready
                        && now.duration_since(s.last_used)
                            >= Duration::from_secs(s.config.idle_timeout_secs)
                })
                .map(|(id, _)| *id)
                .collect();

            expired
                .into_iter()
                .filter_map(|id| map.remove(&id).map(|s| (id, s.handle, s.tunnel)))
                .collect()
        };

        let count = to_close.len();
        for (ds_id, handle, tunnel) in to_close {
            if let Some(h) = handle {
                let _ = h.close().await;
            }
            if let Some(t) = tunnel {
                t.close().await;
            }
            tracing::info!(ds_id = %ds_id, "idle reaper closed inactive connection");
        }
        count
    }

    /// Cleanly disconnects a single data source session and its SSH tunnel.
    pub async fn disconnect(&self, ds_id: DataSourceId) {
        let removed = self.sessions.lock().remove(&ds_id);
        if let Some(s) = removed {
            if let Some(h) = s.handle {
                let _ = h.close().await;
            }
            if let Some(t) = s.tunnel {
                t.close().await;
            }
        }
    }

    /// Gracefully shuts down all live sessions and SSH tunnels (`Cmd+Q`).
    pub async fn shutdown_all(&self) {
        let drained: Vec<ManagedSession> = {
            let mut map = self.sessions.lock();
            map.drain().map(|(_, v)| v).collect()
        };
        for s in drained {
            if let Some(h) = s.handle {
                let _ = h.close().await;
            }
            if let Some(t) = s.tunnel {
                t.close().await;
            }
        }
    }

    /// Runs `EXPLAIN` / `EXPLAIN ANALYZE` using the dialect's [`crate::ExplainProvider`].
    pub async fn explain_sql(
        &self,
        config: &DataSourceConfig,
        sql: &str,
        analyze: bool,
    ) -> Result<crate::ExplainNode> {
        let handle = self.ensure_connected(config, None).await?;
        let driver = self.registry.get(config.dialect)?;
        driver
            .explain_provider()
            .explain(handle.as_ref(), sql, analyze)
            .await
    }

    /// Returns the registered driver for `dialect`.
    pub fn driver(&self, dialect: DialectId) -> Result<Arc<dyn DatabaseDriver>> {
        self.registry.get(dialect)
    }

    fn existing_handle(&self, ds_id: DataSourceId) -> Result<Arc<dyn SessionHandle>> {
        let map = self.sessions.lock();
        let session = map
            .get(&ds_id)
            .ok_or_else(|| AppError::new(ErrorCode::Connection, "No active session"))?;
        if session.state.state() == SessionState::Broken {
            return Err(transaction_broken_error());
        }
        session
            .handle
            .clone()
            .ok_or_else(|| AppError::new(ErrorCode::Connection, "Session handle closed"))
    }

    async fn open_raw(
        &self,
        config: &DataSourceConfig,
        host_key_prompt: Option<HostKeyPromptFn>,
    ) -> Result<(Arc<dyn SessionHandle>, Option<SshTunnel>)> {
        let password = match &config.secret_key_id {
            Some(key_id) => self.secrets.get_secret(key_id)?,
            None => None,
        };
        let ssh_secret = match config.ssh.as_ref().and_then(|s| s.secret_key_id.as_ref()) {
            Some(key_id) => self.secrets.get_secret(key_id)?,
            None => None,
        };
        self.open_raw_with_secrets(config, password, ssh_secret, host_key_prompt)
            .await
    }

    async fn open_raw_with_secrets(
        &self,
        config: &DataSourceConfig,
        password: Option<rudmes_core::SecretString>,
        ssh_secret: Option<rudmes_core::SecretString>,
        host_key_prompt: Option<HostKeyPromptFn>,
    ) -> Result<(Arc<dyn SessionHandle>, Option<SshTunnel>)> {
        let host_key_prompt =
            host_key_prompt.or_else(|| self.default_host_key_prompt.lock().clone());
        let driver = self.registry.get(config.dialect)?;

        let mut effective_host = config
            .host
            .clone()
            .unwrap_or_else(|| "127.0.0.1".to_string());
        let mut effective_port = config
            .port
            .or_else(|| config.dialect.default_port())
            .unwrap_or(0);

        let tunnel = if let Some(ssh) = &config.ssh
            && ssh.enabled
        {
            let t = SshTunnel::open(SshTunnelParams {
                config: ssh.clone(),
                secret: ssh_secret.clone(),
                target_host: effective_host.clone(),
                target_port: effective_port,
                known_hosts_path: None,
                host_key_prompt: host_key_prompt.clone(),
            })
            .await?;
            let addr = t.local_addr();
            effective_host = addr.ip().to_string();
            effective_port = addr.port();
            Some(t)
        } else {
            None
        };

        let ctx = ConnectContext {
            config: config.clone(),
            password,
            ssh_secret,
            effective_host,
            effective_port,
            host_key_prompt,
        };

        match driver.connect(ctx).await {
            Ok(handle) => Ok((handle, tunnel)),
            Err(err) => {
                if let Some(t) = tunnel {
                    t.close().await;
                }
                Err(err)
            }
        }
    }

    async fn apply_server_query_timeout(
        dialect: DialectId,
        handle: &dyn SessionHandle,
        timeout_secs: u64,
    ) {
        let timeout_ms = timeout_secs.saturating_mul(1000);
        match dialect {
            DialectId::MySql | DialectId::MariaDb | DialectId::TiDb | DialectId::SingleStore => {
                // `0` disables server-side MAX_EXECUTION_TIME on MySQL/MariaDB.
                let sql = format!("SET SESSION MAX_EXECUTION_TIME = {timeout_ms}");
                let _ = handle.execute(&sql, &[]).await;
            }
            DialectId::PostgreSql
            | DialectId::CockroachDb
            | DialectId::Greenplum
            | DialectId::Redshift => {
                let sql = if timeout_ms == 0 {
                    "SET SESSION statement_timeout = '0'".to_string()
                } else {
                    format!("SET SESSION statement_timeout = '{timeout_ms}ms'")
                };
                let _ = handle.execute(&sql, &[]).await;
            }
            _ => {}
        }
    }
}

/// Extracts a safe session-context switching statement (`USE <db>` on MySQL/MSSQL or
/// `SET search_path ...` on PostgreSQL) so transparent reconnect on an idle Auto-Commit
/// connection restores the user's selected database automatically.
fn extract_active_schema_sql(dialect: DialectId, sql: &str) -> Option<String> {
    let mut s = sql.trim();
    loop {
        if let Some(rest) = s.strip_prefix("--") {
            s = rest.split_once('\n').map_or("", |(_, after)| after.trim());
        } else if let Some(rest) = s.strip_prefix("/*") {
            s = rest.split_once("*/").map_or("", |(_, after)| after.trim());
        } else {
            break;
        }
    }
    let clean = s.trim().trim_end_matches(';').trim();
    if clean.is_empty() || clean.contains(';') {
        return None;
    }
    let upper = clean.to_ascii_uppercase();
    match dialect {
        DialectId::MySql
        | DialectId::MariaDb
        | DialectId::TiDb
        | DialectId::SingleStore
        | DialectId::MsSql
            if upper.starts_with("USE ") && clean.split_whitespace().count() == 2 =>
        {
            Some(clean.to_string())
        }
        DialectId::PostgreSql
        | DialectId::CockroachDb
        | DialectId::Greenplum
        | DialectId::Redshift
            if upper.starts_with("SET ") && upper.contains("SEARCH_PATH") =>
        {
            Some(clean.to_string())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traits::{
        CancelHandle, CatalogIntrospector, DdlGenerator, ExplainNode, ExplainProvider,
        ObjectSummary, SchemaInfo, TableDetailInfo, TypeSystem,
    };
    use async_trait::async_trait;
    use rudmes_core::{IntrospectionLevel, ObjectKind};
    use rudmes_crypto::InMemorySecretStore;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MockCancel {
        soft_calls: Arc<AtomicUsize>,
        force_calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl CancelHandle for MockCancel {
        async fn cancel(&self) -> Result<()> {
            self.soft_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        async fn force_kill(&self) -> Result<()> {
            self.force_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    struct MockSession {
        cancel: Arc<MockCancel>,
        executed: Arc<Mutex<Vec<String>>>,
        alive: Arc<std::sync::atomic::AtomicBool>,
        fail_closed_next: Arc<std::sync::atomic::AtomicBool>,
    }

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
        async fn execute(&self, sql: &str, _params: &[SqlValue]) -> Result<QueryResult> {
            if self.fail_closed_next.swap(false, Ordering::SeqCst) {
                self.alive.store(false, Ordering::SeqCst);
                return Err(AppError::new(
                    ErrorCode::Connection,
                    "MySQL error: Input/output error: Driver error: `Connection to the server is closed.'",
                ));
            }
            self.executed.lock().push(sql.to_string());
            Ok(QueryResult::default())
        }
        async fn execute_stream(
            &self,
            sql: &str,
            _params: &[SqlValue],
            tx: tokio::sync::mpsc::Sender<Result<QueryBatch>>,
        ) -> Result<()> {
            if self.fail_closed_next.swap(false, Ordering::SeqCst) {
                self.alive.store(false, Ordering::SeqCst);
                return Err(AppError::new(
                    ErrorCode::Connection,
                    "MySQL error: Input/output error: Driver error: `Connection to the server is closed.'",
                ));
            }
            self.executed.lock().push(sql.to_string());
            let _ = tx
                .send(Ok(QueryBatch {
                    columns: Vec::new(),
                    rows: Vec::new(),
                    affected_rows: Some(0),
                    done: true,
                }))
                .await;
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
            self.cancel.clone()
        }
        fn is_alive(&self) -> bool {
            self.alive.load(Ordering::SeqCst)
        }
        async fn close(&self) -> Result<()> {
            self.alive.store(false, Ordering::SeqCst);
            Ok(())
        }
    }

    struct DummyTypes;
    impl TypeSystem for DummyTypes {
        fn dialect(&self) -> DialectId {
            DialectId::MySql
        }
    }
    struct DummyIntro;
    #[async_trait]
    impl CatalogIntrospector for DummyIntro {
        async fn list_schemas(&self, _s: &dyn SessionHandle) -> Result<Vec<SchemaInfo>> {
            Ok(Vec::new())
        }
        async fn list_objects(
            &self,
            _s: &dyn SessionHandle,
            _sc: &str,
            _l: IntrospectionLevel,
        ) -> Result<Vec<ObjectSummary>> {
            Ok(Vec::new())
        }
        async fn introspect_object(
            &self,
            _s: &dyn SessionHandle,
            sc: &str,
            n: &str,
            k: ObjectKind,
            _l: IntrospectionLevel,
        ) -> Result<TableDetailInfo> {
            Ok(TableDetailInfo {
                summary: ObjectSummary {
                    catalog_name: String::new(),
                    schema_name: sc.into(),
                    name: n.into(),
                    kind: k,
                    row_estimate: None,
                    comment: None,
                },
                columns: Vec::new(),
                indexes: Vec::new(),
                foreign_keys: Vec::new(),
                ddl_source: None,
            })
        }
    }
    struct DummyDdl;
    impl DdlGenerator for DummyDdl {
        fn dialect(&self) -> DialectId {
            DialectId::MySql
        }
        fn generate_create_table(&self, _d: &TableDetailInfo) -> String {
            String::new()
        }
    }
    struct DummyExplain;
    #[async_trait]
    impl ExplainProvider for DummyExplain {
        async fn explain(
            &self,
            _s: &dyn SessionHandle,
            _sql: &str,
            _a: bool,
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
    struct MockDriver {
        cancel: Arc<MockCancel>,
        executed: Arc<Mutex<Vec<String>>>,
        connects: Arc<AtomicUsize>,
        fail_closed_next: Arc<std::sync::atomic::AtomicBool>,
        types: DummyTypes,
        intro: DummyIntro,
        ddl: DummyDdl,
        explain: DummyExplain,
    }
    #[async_trait]
    impl DatabaseDriver for MockDriver {
        fn dialect(&self) -> DialectId {
            DialectId::MySql
        }
        async fn connect(&self, _ctx: ConnectContext) -> Result<Arc<dyn SessionHandle>> {
            self.connects.fetch_add(1, Ordering::SeqCst);
            Ok(Arc::new(MockSession {
                cancel: self.cancel.clone(),
                executed: self.executed.clone(),
                alive: Arc::new(std::sync::atomic::AtomicBool::new(true)),
                fail_closed_next: self.fail_closed_next.clone(),
            }))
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

    #[tokio::test]
    async fn applies_server_timeout_once_and_force_interrupt_respects_manual_tx_rule() {
        let soft = Arc::new(AtomicUsize::new(0));
        let force = Arc::new(AtomicUsize::new(0));
        let executed = Arc::new(Mutex::new(Vec::new()));

        let mut reg = DriverRegistry::new();
        reg.register(Arc::new(MockDriver {
            cancel: Arc::new(MockCancel {
                soft_calls: soft.clone(),
                force_calls: force.clone(),
            }),
            executed: executed.clone(),
            connects: Arc::new(AtomicUsize::new(0)),
            fail_closed_next: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            types: DummyTypes,
            intro: DummyIntro,
            ddl: DummyDdl,
            explain: DummyExplain,
        }));
        let mgr = ConnectionManager::new(Arc::new(reg), Arc::new(InMemorySecretStore::new()));
        let cfg = DataSourceConfig::new("dev-mysql", DialectId::MySql);

        let (tx1, _rx1) = tokio::sync::mpsc::channel(4);
        mgr.execute_stream_with_timeout(&cfg, "SELECT 1", &[], Some(45), tx1, None)
            .await
            .unwrap();
        let (tx2, _rx2) = tokio::sync::mpsc::channel(4);
        mgr.execute_stream_with_timeout(&cfg, "SELECT 2", &[], Some(45), tx2, None)
            .await
            .unwrap();

        // Server timeout applied once (cached for subsequent identical threshold).
        {
            let log = executed.lock();
            let timeout_stmts = log
                .iter()
                .filter(|s| s.contains("MAX_EXECUTION_TIME = 45000"))
                .count();
            assert_eq!(timeout_stmts, 1);
        }

        // Force interrupt on auto-commit resets cleanly (`was_in_tx = false`).
        let was_tx = mgr.force_interrupt(cfg.id).await.unwrap();
        assert!(!was_tx);
        assert_eq!(force.load(Ordering::SeqCst), 1);
        assert_eq!(mgr.session_state(cfg.id), SessionState::Disconnected);

        // Force interrupt during manual transaction MUST lock session to `Broken`!
        mgr.begin_transaction(&cfg).await.unwrap();
        assert_eq!(mgr.session_state(cfg.id), SessionState::InTransaction);
        let was_tx2 = mgr.force_interrupt(cfg.id).await.unwrap();
        assert!(was_tx2);
        assert_eq!(mgr.session_state(cfg.id), SessionState::Broken);
        // Subsequent queries MUST fail instead of silently reconnecting!
        let err = match mgr.ensure_connected(&cfg, None).await {
            Ok(_) => panic!("expected TransactionBroken error"),
            Err(e) => e,
        };
        assert_eq!(err.code, ErrorCode::TransactionBroken);
    }

    #[tokio::test]
    async fn auto_commit_stale_connection_reconnects_and_restores_use_db_while_manual_tx_breaks() {
        let executed = Arc::new(Mutex::new(Vec::new()));
        let connects = Arc::new(AtomicUsize::new(0));
        let fail_closed_next = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let mut reg = DriverRegistry::new();
        reg.register(Arc::new(MockDriver {
            cancel: Arc::new(MockCancel {
                soft_calls: Arc::new(AtomicUsize::new(0)),
                force_calls: Arc::new(AtomicUsize::new(0)),
            }),
            executed: executed.clone(),
            connects: connects.clone(),
            fail_closed_next: fail_closed_next.clone(),
            types: DummyTypes,
            intro: DummyIntro,
            ddl: DummyDdl,
            explain: DummyExplain,
        }));
        let mgr = ConnectionManager::new(Arc::new(reg), Arc::new(InMemorySecretStore::new()));
        let cfg = DataSourceConfig::new("dev-mysql", DialectId::MySql);

        // 1. User selects database via `USE esb_main_lite;`
        let (tx1, _rx1) = tokio::sync::mpsc::channel(4);
        mgr.execute_stream_with_timeout(&cfg, "use esb_main_lite;", &[], Some(60), tx1, None)
            .await
            .unwrap();
        assert_eq!(connects.load(Ordering::SeqCst), 1);

        // 2. Remote MySQL closes the idle TCP socket (`wait_timeout` / NAT drop).
        fail_closed_next.store(true, Ordering::SeqCst);

        // 3. In Auto-Commit mode, next query MUST transparently reconnect, restore `USE esb_main_lite`,
        //    and succeed without surfacing `Connection to the server is closed.`!
        let (tx2, _rx2) = tokio::sync::mpsc::channel(4);
        mgr.execute_stream_with_timeout(&cfg, "SELECT * FROM ms_setting", &[], Some(60), tx2, None)
            .await
            .expect("stale auto-commit session should reconnect transparently");
        assert_eq!(connects.load(Ordering::SeqCst), 2);
        {
            let log = executed.lock();
            let restored_use = log
                .iter()
                .filter(|s| s.eq_ignore_ascii_case("use esb_main_lite"))
                .count();
            assert!(
                restored_use >= 1,
                "expected active USE database to be restored after reconnect; log={log:?}"
            );
            assert!(log.iter().any(|s| s == "SELECT * FROM ms_setting"));
        }

        // 4. In Manual Transaction mode, a dropped connection MUST NOT auto-reconnect —
        //    it MUST transition to `SessionState::Broken` and return an error!
        mgr.begin_transaction(&cfg).await.unwrap();
        fail_closed_next.store(true, Ordering::SeqCst);
        let (tx3, _rx3) = tokio::sync::mpsc::channel(4);
        let res = mgr
            .execute_stream_with_timeout(&cfg, "SELECT 1", &[], Some(60), tx3, None)
            .await;
        assert!(res.is_err(), "manual tx drop must fail loudly");
        assert_eq!(
            connects.load(Ordering::SeqCst),
            2,
            "must not silently reconnect in tx"
        );
        assert_eq!(mgr.session_state(cfg.id), SessionState::Broken);
    }
}
