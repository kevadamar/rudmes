//! Event-driven Tokio ↔ GPUI bridge with cancellation registry.
//!
//! Zero busy-polling: background futures deliver results to the GPUI thread
//! via `tokio::sync::oneshot` awaited inside `gpui::AsyncApp`.

use anyhow::{Context as _, Result};
use gpui::{App, AsyncApp};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// Handle returned for a cancellable task spawned on [`TokioBridge`].
#[derive(Debug, Clone)]
pub struct TaskHandle {
    #[allow(dead_code)] // Consumed by Phase 1–2 query cancellation registry UI.
    pub id: u64,
    #[allow(dead_code)] // Consumed by Phase 1–2 per-task cancel action.
    token: CancellationToken,
}

impl TaskHandle {
    /// Signals cooperative cancellation for this task.
    #[allow(dead_code)]
    pub fn cancel(&self) {
        self.token.cancel();
    }

    /// Returns whether cancellation has been requested.
    #[allow(dead_code)]
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.token.is_cancelled()
    }
}

/// Shared background multi-thread Tokio runtime and active-task registry.
#[derive(Clone)]
pub struct TokioBridge {
    runtime: Arc<Runtime>,
    next_id: Arc<AtomicU64>,
    tokens: Arc<Mutex<HashMap<u64, CancellationToken>>>,
}

impl std::fmt::Debug for TokioBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokioBridge")
            .field("active_tasks", &self.tokens.lock().len())
            .finish_non_exhaustive()
    }
}

impl TokioBridge {
    /// Creates a lightweight Tokio runtime capped at `min(4, num_cpus)` workers.
    pub fn new() -> Result<Self> {
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2);
        let worker_threads = cores.clamp(1, 4);
        let runtime = Builder::new_multi_thread()
            .worker_threads(worker_threads)
            .thread_name("rudmes-tokio")
            .enable_all()
            .build()
            .context("building Tokio runtime")?;

        Ok(Self {
            runtime: Arc::new(runtime),
            next_id: Arc::new(AtomicU64::new(1)),
            tokens: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// Registers and spawns a cancellable future on the background Tokio runtime.
    pub fn spawn_cancellable<T, F, Fut>(&self, build: F) -> (TaskHandle, oneshot::Receiver<T>)
    where
        T: Send + 'static,
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
    {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let token = CancellationToken::new();
        self.tokens.lock().insert(id, token.clone());

        let (tx, rx) = oneshot::channel();
        let registry = self.tokens.clone();
        let task_token = token.clone();

        self.runtime.spawn(async move {
            let value = build(task_token).await;
            registry.lock().remove(&id);
            let _ = tx.send(value);
        });

        (TaskHandle { id, token }, rx)
    }

    /// Spawns a background Tokio task and returns a cancellable `gpui::Task<Option<T>>`.
    /// Dropping the returned GPUI task automatically signals cooperative cancellation.
    pub fn spawn_gpui_task<T, F, Fut>(&self, cx: &mut App, build: F) -> gpui::Task<Option<T>>
    where
        T: Send + 'static,
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
    {
        struct CancelOnDrop(TaskHandle);
        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                self.0.cancel();
            }
        }
        let (handle, rx) = self.spawn_cancellable(build);
        cx.spawn(async move |_| {
            let _guard = CancelOnDrop(handle);
            rx.await.ok()
        })
    }

    /// Spawns a background Tokio task and invokes `on_complete` on the GPUI main
    /// thread as soon as the oneshot completes (no polling loop).
    pub fn spawn_to_gpui<T, F, Fut, C>(&self, cx: &mut App, build: F, on_complete: C) -> TaskHandle
    where
        T: Send + 'static,
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
        C: FnOnce(T, &mut AsyncApp) + 'static,
    {
        let (handle, rx) = self.spawn_cancellable(build);
        cx.spawn(async move |cx: &mut AsyncApp| {
            if let Ok(value) = rx.await {
                on_complete(value, cx);
            }
        })
        .detach();
        handle
    }

    /// Spawns a streaming background task with bounded backpressure (`mpsc::channel(capacity)`),
    /// delivering each item to the GPUI thread without polling.
    pub fn spawn_stream_to_gpui<T, F, Fut, C>(
        &self,
        cx: &mut App,
        capacity: usize,
        build: F,
        mut on_item: C,
    ) -> TaskHandle
    where
        T: Send + 'static,
        F: FnOnce(CancellationToken, mpsc::Sender<T>) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
        C: FnMut(T, &mut AsyncApp) + 'static,
    {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let token = CancellationToken::new();
        self.tokens.lock().insert(id, token.clone());

        let (tx, mut rx) = mpsc::channel(capacity.max(1));
        let registry = self.tokens.clone();
        let task_token = token.clone();

        self.runtime.spawn(async move {
            build(task_token, tx).await;
            registry.lock().remove(&id);
        });

        cx.spawn(async move |cx: &mut AsyncApp| {
            while let Some(item) = rx.recv().await {
                on_item(item, cx);
            }
        })
        .detach();
        TaskHandle { id, token }
    }

    /// Number of currently registered background tasks.
    #[must_use]
    pub fn active_task_count(&self) -> usize {
        self.tokens.lock().len()
    }

    /// Cancels all active tasks (invoked during graceful shutdown).
    pub fn cancel_all(&self) {
        let mut map = self.tokens.lock();
        for (_, token) in map.drain() {
            token.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawns_and_completes_without_polling() {
        let bridge = TokioBridge::new().unwrap();
        let (_handle, rx) = bridge.spawn_cancellable(|_token| async { 21 + 21 });
        let result = bridge.runtime.block_on(rx).unwrap();
        assert_eq!(result, 42);
        assert_eq!(bridge.active_task_count(), 0);
    }

    #[test]
    fn cancel_all_triggers_tokens() {
        let bridge = TokioBridge::new().unwrap();
        let (handle, _rx) = bridge.spawn_cancellable(|token| async move {
            token.cancelled().await;
            "cancelled"
        });
        assert!(!handle.is_cancelled());
        bridge.cancel_all();
        assert!(handle.is_cancelled());
    }

    #[test]
    fn runtime_supports_async_tcp_io() {
        let bridge = TokioBridge::new().unwrap();
        let (_handle, rx) = bridge.spawn_cancellable(|_token| async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let accept = tokio::spawn(async move { listener.accept().await.is_ok() });
            let connected = tokio::net::TcpStream::connect(addr).await.is_ok();
            let accepted = accept.await.unwrap();
            connected && accepted
        });
        assert!(bridge.runtime.block_on(rx).unwrap());
    }

    #[test]
    fn connection_manager_tcp_drivers_never_panic_on_tokio_bridge() {
        rudmes_crypto::ensure_crypto_provider();
        let bridge = TokioBridge::new().unwrap();
        let mut reg = rudmes_driver::DriverRegistry::new();
        reg.register(Arc::new(rudmes_driver_postgres::PostgresDriver::new()));
        reg.register(Arc::new(rudmes_driver_mysql::MySqlDriver::new()));
        let secrets = Arc::new(rudmes_crypto::InMemorySecretStore::new());
        let mgr = Arc::new(rudmes_driver::ConnectionManager::new(
            Arc::new(reg),
            secrets,
        ));

        // Probe Postgres & MySQL via TlsMode::Prefer (default UI mode) on a closed
        // loopback port so TCP + rustls negotiation executes inside TokioBridge and
        // returns a clean structured error (never panicking with IO disabled).
        for dialect in [
            rudmes_core::DialectId::PostgreSql,
            rudmes_core::DialectId::MySql,
        ] {
            let mgr_c = mgr.clone();
            let (_h, rx) = bridge.spawn_cancellable(move |_token| async move {
                let mut cfg = rudmes_core::DataSourceConfig::new("probe", dialect);
                cfg.host = Some("127.0.0.1".into());
                cfg.port = Some(1);
                cfg.database = Some("test".into());
                cfg.username = Some("test".into());
                cfg.tls_mode = rudmes_core::TlsMode::Prefer;
                mgr_c.test_connection(&cfg, None, None, None).await
            });
            let res = bridge.runtime.block_on(rx).unwrap();
            assert!(res.is_err(), "closed port should return Err, not Ok");
        }
    }
}
