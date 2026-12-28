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

/// Short-lived read-only session dedicated to background catalog introspection so
/// metadata queries never block or collide with the interactive SQL Console session.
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
        {
            let mut map = self.sessions.lock();
            if let Some(existing) = map.get_mut(&config.id) {
                if existing.state.state() == SessionState::Broken {
                    return Err(transaction_broken_error());
                }
                if let Some(h) = &existing.handle
                    && h.is_alive()
                {
                    existing.last_used = Instant::now();
                    return Ok(h.clone());
                }
                // Dead transport: run state-machine rule before allowing reconnect!
                if !existing
                    .state
                    .on_connection_lost("underlying transport disconnected")
                {
                    return Err(transaction_broken_error());
                }
            }
        }

        let (handle, tunnel) = self.open_raw(config, host_key_prompt).await?;

        if config.read_only {
            let _ = handle.set_read_only(true).await;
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
            .and_then(|s| s.tunnel.as_ref().map(SshTunnel::local_addr));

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

    /// Executes SQL with Read-Only guard & transaction-safe disconnect enforcement.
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

        let handle = self.ensure_connected(config, host_key_prompt).await?;

        {
            let mut map = self.sessions.lock();
            if let Some(s) = map.get_mut(&config.id) {
                s.state.begin_execute()?;
                s.last_used = Instant::now();
            }
        }
        let mut guard = ExecuteGuard {
            sessions: self.sessions.clone(),
            ds_id: config.id,
            handle: handle.clone(),
            completed: false,
        };

        let result = handle.execute(sql, params).await;

        let mut map = self.sessions.lock();
        if let Some(s) = map.get_mut(&config.id) {
            s.last_used = Instant::now();
            match &result {
                Ok(_) => s.state.finish_execute(),
                Err(_) if !handle.is_alive() => {
                    let _ = s
                        .state
                        .on_connection_lost("connection dropped during query");
                }
                Err(_) => s.state.finish_execute(),
            }
        }
        guard.completed = true;

        result
    }

    /// Streams SQL results over a bounded channel (`cap = 16`).
    pub async fn execute_stream(
        &self,
        config: &DataSourceConfig,
        sql: &str,
        params: &[SqlValue],
        tx: tokio::sync::mpsc::Sender<Result<QueryBatch>>,
        host_key_prompt: Option<HostKeyPromptFn>,
    ) -> Result<()> {
        if config.read_only && is_mutating_sql(sql) {
            return Err(AppError::new(
                ErrorCode::ReadOnlyGuard,
                "Blocked mutating SQL on a Read-Only data source",
            ));
        }
        let handle = self.ensure_connected(config, host_key_prompt).await?;

        {
            let mut map = self.sessions.lock();
            if let Some(s) = map.get_mut(&config.id) {
                s.state.begin_execute()?;
                s.last_used = Instant::now();
            }
        }
        let mut guard = ExecuteGuard {
            sessions: self.sessions.clone(),
            ds_id: config.id,
            handle: handle.clone(),
            completed: false,
        };

        let result = handle.execute_stream(sql, params, tx).await;

        let mut map = self.sessions.lock();
        if let Some(s) = map.get_mut(&config.id) {
            s.last_used = Instant::now();
            match &result {
                Ok(()) => s.state.finish_execute(),
                Err(_) if !handle.is_alive() => {
                    let _ = s
                        .state
                        .on_connection_lost("connection dropped during streaming query");
                }
                Err(_) => s.state.finish_execute(),
            }
        }
        guard.completed = true;

        result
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
}
