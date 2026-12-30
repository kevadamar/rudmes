//! Native desktop entrypoint for `rudmes` (Rust + GPUI).

mod crash;
mod logging;
mod memory;
mod tokio_bridge;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use anyhow::Result;
use gpui::{
    AppContext as _, Bounds, Menu, MenuItem, SystemMenuType, WindowBounds, WindowOptions, px, size,
};
use gpui_component::theme::ThemeMode;
use gpui_component::{Root, TitleBar};
use rudmes_core::{DataSourceConfig, DataSourceId, DialectId};
use rudmes_crypto::{EncryptedVaultStore, KeychainStore, SecretStore, default_secret_key_id};
use rudmes_driver::{ConnectionManager, DriverRegistry, SessionState, parse_connection_url};
use rudmes_driver_mysql::MySqlDriver;
use rudmes_driver_postgres::PostgresDriver;
use rudmes_driver_sqlite::{SqliteDriver, seed_demo_database};
use rudmes_grid::ChunkedColumnStore;
use rudmes_introspect::IntrospectionOrchestrator;
use rudmes_io::{
    DumpEngine, DumpProgress, prepare_dump_command_with_options, run_builtin_sql_dump, run_cli_dump,
};
use rudmes_ssh::{HostKeyChallenge, HostKeyDecision};
use rudmes_storage::{CatalogStore, DataSourceStore, HistoryStore, StateStore, default_data_dir};
use rudmes_ui::{
    AiBackendKind, AiInlinePrompt, AiSettingsConfig, ConnectionTestResult, CopilotAuthCallbacks,
    CopilotDeviceCodeInfo, DumpDatabase, ExplainViewNode, GotoDatabaseObject, InlineCompletionHook,
    NewConnection, NewSqlConsole, OpenCommandPalette, OpenFile, OpenHistory, OpenNotebook,
    OpenSettings, QueryRunOutcome, QuickDoc, QuitApp, QuitChoice, ReclaimMemory, RefreshCatalog,
    RefreshResult, ScrollFromEditor, ServiceRow, ShellHooks, TofuChoice, ToggleBottomDock,
    ToggleLeftDock, ToggleRightDock, ToggleTheme, WorkspaceShell, ZoomIn, ZoomOut, ZoomReset,
    apply_rudmes_theme, default_key_bindings, open_ssh_tofu_dialog,
};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_bridge::TokioBridge;
use tokio_util::sync::CancellationToken;

/// Tracks active streaming query cancellation tokens per Data Source so
/// Stop (`⌘F2`), Force Stop, and Auto-Timeout Watchdog abort both server & client cleanly.
#[derive(Clone, Default)]
struct ActiveExecutions {
    inner: Arc<parking_lot::Mutex<HashMap<DataSourceId, ActiveExecTokens>>>,
}

#[derive(Clone)]
struct ActiveExecTokens {
    soft: CancellationToken,
    force: CancellationToken,
}

impl ActiveExecutions {
    fn register(&self, ds_id: DataSourceId) -> ActiveExecTokens {
        let tokens = ActiveExecTokens {
            soft: CancellationToken::new(),
            force: CancellationToken::new(),
        };
        self.inner.lock().insert(ds_id, tokens.clone());
        tokens
    }

    fn cancel_soft(&self, ds_id: DataSourceId) {
        if let Some(tok) = self.inner.lock().get(&ds_id) {
            tok.soft.cancel();
        }
    }

    fn cancel_force(&self, ds_id: DataSourceId) {
        if let Some(tok) = self.inner.lock().get(&ds_id) {
            tok.soft.cancel();
            tok.force.cancel();
        }
    }

    fn remove(&self, ds_id: DataSourceId) {
        self.inner.lock().remove(&ds_id);
    }
}

struct ActiveExecGuard {
    registry: ActiveExecutions,
    ds_id: DataSourceId,
}

impl Drop for ActiveExecGuard {
    fn drop(&mut self) {
        self.registry.remove(self.ds_id);
    }
}

/// Tracks active SQL dump cancellation tokens per Data Source so clicking
/// **Stop Dump** aborts built-in streaming or kills native CLI immediately.
#[derive(Clone, Default)]
struct ActiveDumps {
    inner: Arc<parking_lot::Mutex<HashMap<DataSourceId, (u64, CancellationToken)>>>,
    next_seq: Arc<std::sync::atomic::AtomicU64>,
}

impl ActiveDumps {
    fn register(&self, ds_id: DataSourceId, token: CancellationToken) -> u64 {
        let seq = self
            .next_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some((_, prev)) = self.inner.lock().insert(ds_id, (seq, token)) {
            prev.cancel();
        }
        seq
    }

    fn cancel(&self, ds_id: DataSourceId) {
        if let Some((_, tok)) = self.inner.lock().get(&ds_id) {
            tok.cancel();
        }
    }

    fn remove_if_seq(&self, ds_id: DataSourceId, seq: u64) {
        let mut map = self.inner.lock();
        if map.get(&ds_id).is_some_and(|(cur, _)| *cur == seq) {
            map.remove(&ds_id);
        }
    }
}

struct ActiveDumpGuard {
    registry: ActiveDumps,
    ds_id: DataSourceId,
    seq: u64,
}

impl Drop for ActiveDumpGuard {
    fn drop(&mut self) {
        self.registry.remove_if_seq(self.ds_id, self.seq);
    }
}

fn parse_smoke_exit_ms() -> Option<u64> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--smoke-exit-after-ms" {
            return args.next().and_then(|v| v.parse::<u64>().ok());
        }
        if let Some(rest) = arg.strip_prefix("--smoke-exit-after-ms=") {
            return rest.parse::<u64>().ok();
        }
    }
    None
}

fn explain_to_view(node: rudmes_driver::ExplainNode) -> ExplainViewNode {
    ExplainViewNode {
        operator: node.operator,
        relation: node.relation,
        estimated_cost: node.estimated_cost,
        estimated_rows: node.estimated_rows,
        actual_time_ms: node.actual_time_ms,
        actual_rows: node.actual_rows,
        detail: node.detail,
        children: node.children.into_iter().map(explain_to_view).collect(),
    }
}

fn build_app_menus() -> Vec<Menu> {
    vec![
        Menu::new("rudmes").items(vec![
            MenuItem::action("Command Palette…", OpenCommandPalette),
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Quit rudmes", QuitApp),
        ]),
        Menu::new("File").items(vec![
            MenuItem::action("New Connection…", NewConnection),
            MenuItem::action("New SQL Console", NewSqlConsole),
            MenuItem::action("New SQL Notebook", OpenNotebook),
            MenuItem::action("Open File…", OpenFile),
            MenuItem::separator(),
            MenuItem::action("Dump Database / Schema to .sql…", DumpDatabase),
        ]),
        Menu::new("Navigate").items(vec![
            MenuItem::action("Go to Database Object…", GotoDatabaseObject),
            MenuItem::action("Query History…", OpenHistory),
            MenuItem::action("Quick Documentation", QuickDoc),
            MenuItem::action("Refresh Catalog", RefreshCatalog),
            MenuItem::action("Scroll From Editor", ScrollFromEditor),
            MenuItem::action("AI Inline SQL Prompt…", AiInlinePrompt),
            MenuItem::separator(),
            MenuItem::action("Command Palette…", OpenCommandPalette),
        ]),
        Menu::new("View").items(vec![
            MenuItem::action("Toggle Database Explorer", ToggleLeftDock),
            MenuItem::action("Toggle Bottom Drawer", ToggleBottomDock),
            MenuItem::action("Toggle Right Inspector", ToggleRightDock),
            MenuItem::separator(),
            MenuItem::action("Zoom In", ZoomIn),
            MenuItem::action("Zoom Out", ZoomOut),
            MenuItem::action("Reset Zoom (100%)", ZoomReset),
            MenuItem::separator(),
            MenuItem::action("Toggle Light / Dark Theme", ToggleTheme),
            MenuItem::action("Reclaim OS Memory", ReclaimMemory),
        ]),
    ]
}

const AI_KEYCHAIN_SECRET_ID: &str = "ai_byok_api_key";

/// Builds a concise, distinguishable result-tab title (e.g. `SELECT branch`) so
/// multiple open Result tabs are immediately recognizable, ignoring leading `--` comments.
fn extract_result_tab_title(sql: &str) -> String {
    let stripped: String = sql
        .lines()
        .map(|line| line.split("--").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ");
    let tokens: Vec<&str> = stripped.split_whitespace().collect();
    if tokens.is_empty() {
        return "Result".to_string();
    }
    let first_upper = tokens[0].to_ascii_uppercase();
    if first_upper == "SELECT"
        && let Some(pos) = tokens.iter().position(|t| t.eq_ignore_ascii_case("FROM"))
        && let Some(tbl) = tokens.get(pos + 1)
    {
        let clean = tbl
            .trim_matches(|c: char| matches!(c, '`' | '"' | '[' | ']' | ';' | '(' | ')' | ','))
            .rsplit('.')
            .next()
            .unwrap_or(tbl)
            .trim_matches(|c: char| matches!(c, '`' | '"' | '[' | ']'));
        if !clean.is_empty() {
            return format!("SELECT {clean}");
        }
    }
    let preview: String = tokens.iter().take(4).copied().collect::<Vec<_>>().join(" ");
    if preview.len() > 28 {
        let mut cut = 28;
        while cut > 0 && !preview.is_char_boundary(cut) {
            cut -= 1;
        }
        format!("{}…", &preview[..cut])
    } else {
        preview
    }
}

#[cfg(feature = "ai")]
fn resolve_live_ai_settings(state_store: Option<&StateStore>) -> AiSettingsConfig {
    let mut saved = state_store
        .and_then(|s| {
            s.get_setting::<AiSettingsConfig>("ai_settings")
                .ok()
                .flatten()
        })
        .unwrap_or_default();
    if let Ok(v) = std::env::var("RUDMES_AI_ENABLED") {
        saved.enabled = v == "1" || v.eq_ignore_ascii_case("true");
    }
    if let Ok(p) = std::env::var("RUDMES_AI_PROVIDER") {
        saved.backend = match p.to_ascii_lowercase().as_str() {
            "openai" => AiBackendKind::OpenAi,
            "anthropic" => AiBackendKind::Anthropic,
            "gemini" => AiBackendKind::Gemini,
            "copilot" => AiBackendKind::CopilotLsp,
            _ => AiBackendKind::Ollama,
        };
    }
    if let Ok(url) = std::env::var("RUDMES_AI_ENDPOINT")
        && !url.trim().is_empty()
    {
        saved.endpoint_url = url;
    }
    if let Ok(model) = std::env::var("RUDMES_AI_MODEL")
        && !model.trim().is_empty()
    {
        saved.model = model;
    }
    saved
}

#[cfg(feature = "ai")]
fn to_copilot_config(saved: &AiSettingsConfig) -> rudmes_ai::CopilotConfig {
    rudmes_ai::CopilotConfig {
        enabled: saved.enabled && saved.backend == AiBackendKind::CopilotLsp,
        binary_path: saved.copilot_binary.clone(),
        idle_timeout_secs: saved.copilot_idle_mins.saturating_mul(60),
        secret_key_id: Some(AI_KEYCHAIN_SECRET_ID.to_string()),
    }
}

fn build_ai_prompt_hook(
    _catalog: Option<CatalogStore>,
    _state_store: Option<StateStore>,
    _secrets: Arc<dyn SecretStore>,
    #[cfg(feature = "ai")] copilot: Arc<rudmes_ai::CopilotManager>,
    _bridge: TokioBridge,
) -> Option<rudmes_ui::AiPromptHook> {
    #[cfg(feature = "ai")]
    {
        Some(Arc::new(move |ds_id, mode, prompt, done, cx| {
            let catalog = _catalog.clone();
            let state_store = _state_store.clone();
            let secrets = _secrets.clone();
            let copilot = copilot.clone();
            _bridge.spawn_to_gpui(
                cx,
                move |_| async move {
                    let saved = resolve_live_ai_settings(state_store.as_ref());
                    if !saved.enabled {
                        return Err(
                            "AI assistant is disabled — enable it in Settings → AI & Copilot (⌘,)."
                                .to_string(),
                        );
                    }

                    let ddl = catalog
                        .as_ref()
                        .and_then(|cat| {
                            let objs = cat.list_objects(ds_id, None, None, 20).ok()?;
                            let names: Vec<String> = objs.into_iter().map(|o| o.name).collect();
                            Some(rudmes_ai::build_schema_context_ddl(
                                cat, ds_id, &names, 4000,
                            ))
                        })
                        .unwrap_or_default();
                    let sql_mode = match mode.as_str() {
                        "Explain" => rudmes_ai::SqlPromptMode::Explain,
                        "Optimize" => rudmes_ai::SqlPromptMode::Optimize,
                        "Fix" => rudmes_ai::SqlPromptMode::Fix,
                        _ => rudmes_ai::SqlPromptMode::Generate,
                    };
                    let full_prompt = rudmes_ai::build_sql_prompt(sql_mode, &ddl, &prompt);

                    if saved.backend == AiBackendKind::CopilotLsp {
                        let prompt_doc = if ddl.is_empty() {
                            format!("-- {prompt}\n")
                        } else {
                            format!("-- {prompt}\n\n\n/* Schema (DDL only):\n{ddl}\n*/\n")
                        };
                        let res = tokio::task::spawn_blocking(move || {
                            copilot.request_inline_completion_for_text(
                                "file:///rudmes_prompt.sql",
                                &prompt_doc,
                                1,
                                0,
                            )
                        })
                        .await
                        .map_err(|e| format!("Copilot task failed: {e}"))?;
                        let text = res.map_err(|e| e.to_string())?.ok_or_else(|| {
                            "Copilot LSP returned no completion — check Sign-In status in Settings → AI & Copilot.".to_string()
                        })?;
                        return Ok(text);
                    }

                    let provider = match saved.backend {
                        AiBackendKind::OpenAi => rudmes_ai::AiProvider::OpenAi,
                        AiBackendKind::Anthropic => rudmes_ai::AiProvider::Anthropic,
                        AiBackendKind::Gemini => rudmes_ai::AiProvider::Gemini,
                        AiBackendKind::Ollama | AiBackendKind::CopilotLsp => {
                            rudmes_ai::AiProvider::Ollama
                        }
                    };
                    let cfg = rudmes_ai::ByokConfig {
                        enabled: true,
                        provider,
                        endpoint_url: saved.endpoint_url,
                        model: saved.model,
                        secret_key_id: Some(AI_KEYCHAIN_SECRET_ID.to_string()),
                        allow_row_data: saved.allow_row_data,
                    };
                    let api_key = secrets.get_secret(AI_KEYCHAIN_SECRET_ID).ok().flatten();
                    rudmes_ai::complete_byok(&cfg, api_key.as_ref(), &full_prompt)
                        .await
                        .map(|s| rudmes_ai::strip_code_fences(&s))
                        .map_err(|e| e.to_string())
                },
                move |res, cx| {
                    cx.update(|cx| done(res, cx));
                },
            );
        }))
    }
    #[cfg(not(feature = "ai"))]
    {
        None
    }
}

fn build_inline_completion_hook(
    _catalog: Option<CatalogStore>,
    _state_store: Option<StateStore>,
    _secrets: Arc<dyn SecretStore>,
    #[cfg(feature = "ai")] copilot: Arc<rudmes_ai::CopilotManager>,
    _bridge: TokioBridge,
) -> Option<InlineCompletionHook> {
    #[cfg(feature = "ai")]
    {
        Some(Arc::new(move |req, cx| {
            let catalog = _catalog.clone();
            let state_store = _state_store.clone();
            let secrets = _secrets.clone();
            let copilot = copilot.clone();
            let task = _bridge.spawn_gpui_task(cx, move |_token| async move {
                let saved = resolve_live_ai_settings(state_store.as_ref());
                if !saved.enabled || !saved.inline_ghost_text {
                    return Ok(None);
                }

                let ddl = catalog
                    .as_ref()
                    .and_then(|cat| {
                        let objs = cat.list_objects(req.data_source_id, None, None, 20).ok()?;
                        let names: Vec<String> = objs.into_iter().map(|o| o.name).collect();
                        Some(rudmes_ai::build_schema_context_ddl(
                            cat,
                            req.data_source_id,
                            &names,
                            3000,
                        ))
                    })
                    .unwrap_or_default();

                if saved.backend == AiBackendKind::CopilotLsp {
                    let uri = format!("file:///rudmes/{}.sql", req.tab_id);
                    // Append schema DDL below the active SQL so caret `(line, character)` stays unchanged
                    // while giving GitHub Copilot full schema awareness (zero row data!).
                    let doc_with_schema = if ddl.is_empty() {
                        req.sql
                    } else {
                        format!("{}\n\n/* Schema (DDL only):\n{ddl}\n*/\n", req.sql)
                    };
                    let line = req.line;
                    let character = req.character;
                    let res = tokio::task::spawn_blocking(move || {
                        copilot.request_inline_completion_for_text(
                            &uri,
                            &doc_with_schema,
                            line,
                            character,
                        )
                    })
                    .await;
                    return match res {
                        Ok(Ok(opt)) => Ok(opt),
                        Ok(Err(err)) => {
                            tracing::debug!(error = %err, "copilot inline completion skipped");
                            Ok(None)
                        }
                        Err(_) => Ok(None),
                    };
                }

                let mut split = req.cursor_offset.min(req.sql.len());
                while split > 0 && !req.sql.is_char_boundary(split) {
                    split -= 1;
                }
                let prefix = &req.sql[..split];
                let suffix = &req.sql[split..];
                let fim_prompt = rudmes_ai::build_fim_sql_prompt(&ddl, prefix, suffix);

                let provider = match saved.backend {
                    AiBackendKind::OpenAi => rudmes_ai::AiProvider::OpenAi,
                    AiBackendKind::Anthropic => rudmes_ai::AiProvider::Anthropic,
                    AiBackendKind::Gemini => rudmes_ai::AiProvider::Gemini,
                    AiBackendKind::Ollama | AiBackendKind::CopilotLsp => {
                        rudmes_ai::AiProvider::Ollama
                    }
                };
                let cfg = rudmes_ai::ByokConfig {
                    enabled: true,
                    provider,
                    endpoint_url: saved.endpoint_url,
                    model: saved.model,
                    secret_key_id: Some(AI_KEYCHAIN_SECRET_ID.to_string()),
                    allow_row_data: saved.allow_row_data,
                };
                let api_key = secrets.get_secret(AI_KEYCHAIN_SECRET_ID).ok().flatten();
                match rudmes_ai::complete_byok(&cfg, api_key.as_ref(), &fim_prompt).await {
                    Ok(raw) => {
                        let clean = rudmes_ai::strip_code_fences(&raw);
                        Ok((!clean.is_empty()).then_some(clean))
                    }
                    Err(err) => {
                        tracing::debug!(error = %err, "BYOK inline completion skipped");
                        Ok(None)
                    }
                }
            });
            cx.spawn(async move |_| match task.await {
                Some(res) => res,
                None => Ok(None),
            })
        }))
    }
    #[cfg(not(feature = "ai"))]
    {
        None
    }
}

fn build_copilot_auth_callbacks(
    #[cfg(feature = "ai")] copilot: Arc<rudmes_ai::CopilotManager>,
    _bridge: TokioBridge,
) -> CopilotAuthCallbacks {
    #[cfg(feature = "ai")]
    {
        let cop_probe = copilot.clone();
        let cop_install = copilot.clone();
        let br_install = _bridge.clone();
        let cop_check = copilot.clone();
        let br_check = _bridge.clone();
        let cop_start = copilot.clone();
        let br_start = _bridge.clone();
        let cop_confirm = copilot.clone();
        let br_confirm = _bridge.clone();
        let cop_out = copilot;
        let br_out = _bridge;

        CopilotAuthCallbacks {
            probe_local: Some(Arc::new(move |binary| {
                let detected = rudmes_ai::detect_copilot_binary(binary);
                (detected.display_label(), cop_probe.cached_signed_in_user())
            })),
            install_server: Some(Arc::new(move |ui_state, window, cx| {
                {
                    let mut g = ui_state.write();
                    g.busy = true;
                    g.status_text =
                        "Installing @github/copilot-language-server into ~/.local/share/rudmes/copilot…"
                            .to_string();
                }
                window.refresh();
                let cop = cop_install.clone();
                let win_h = window.window_handle();
                br_install.spawn_to_gpui(
                    cx,
                    move |_| async move {
                        tokio::task::spawn_blocking(move || {
                            let target_dir =
                                rudmes_ai::default_managed_copilot_dir().ok_or_else(|| {
                                    "Unable to determine local data directory for Copilot server"
                                        .to_string()
                                })?;
                            let bin = rudmes_ai::install_copilot_server(&target_dir)
                                .map_err(|e| e.to_string())?;
                            cop.reconfigure(rudmes_ai::CopilotConfig {
                                enabled: true,
                                binary_path: bin.to_string_lossy().into_owned(),
                                ..Default::default()
                            });
                            let auth = cop.check_auth_status().ok();
                            Ok::<_, String>(auth)
                        })
                        .await
                        .map_err(|e| format!("Task join error: {e}"))?
                    },
                    move |res, cx| {
                        {
                            let mut g = ui_state.write();
                            g.busy = false;
                            match res {
                                Ok(Some(rudmes_ai::CopilotAuthStatus::SignedIn { user })) => {
                                    g.server_detected = true;
                                    g.signed_in_user = Some(user.clone());
                                    g.device_flow = None;
                                    g.status_text = format!(
                                        "Server installed & signed in to GitHub Copilot as @{user}"
                                    );
                                }
                                Ok(_) => {
                                    g.server_detected = true;
                                    g.status_text =
                                        "Copilot server installed — click Sign in to GitHub"
                                            .to_string();
                                }
                                Err(err) => {
                                    g.status_text = err;
                                }
                            }
                        }
                        let _ = win_h.update(cx, |_, w, _| w.refresh());
                    },
                );
            })),
            check_status: Some(Arc::new(move |binary, ui_state, window, cx| {
                {
                    let mut g = ui_state.write();
                    g.busy = true;
                    g.status_text = "Checking GitHub Copilot status…".to_string();
                }
                window.refresh();
                let cop = cop_check.clone();
                let win_h = window.window_handle();
                br_check.spawn_to_gpui(
                    cx,
                    move |_| async move {
                        tokio::task::spawn_blocking(move || {
                            if !binary.is_empty() {
                                cop.reconfigure(rudmes_ai::CopilotConfig {
                                    enabled: true,
                                    binary_path: binary,
                                    ..Default::default()
                                });
                            }
                            cop.check_auth_status()
                        })
                        .await
                        .map_err(|e| format!("Task join error: {e}"))
                        .and_then(|r| r.map_err(|e| e.to_string()))
                    },
                    move |res, cx| {
                        {
                            let mut g = ui_state.write();
                            g.busy = false;
                            match res {
                                Ok(rudmes_ai::CopilotAuthStatus::SignedIn { user }) => {
                                    g.server_detected = true;
                                    g.signed_in_user = Some(user.clone());
                                    g.device_flow = None;
                                    g.status_text =
                                        format!("Signed in to GitHub Copilot as @{user}");
                                }
                                Ok(rudmes_ai::CopilotAuthStatus::NotSignedIn) => {
                                    g.server_detected = true;
                                    g.signed_in_user = None;
                                    g.status_text =
                                        "Not signed in — click Sign in to GitHub".to_string();
                                }
                                Ok(rudmes_ai::CopilotAuthStatus::Error(msg)) => {
                                    g.status_text = msg;
                                }
                                Err(err) => {
                                    g.status_text = err;
                                }
                            }
                        }
                        let _ = win_h.update(cx, |_, w, _| w.refresh());
                    },
                );
            })),
            sign_in_start: Some(Arc::new(move |binary, ui_state, window, cx| {
                {
                    let mut g = ui_state.write();
                    g.busy = true;
                    g.device_flow = None;
                    g.status_text = "Starting GitHub Device Flow…".to_string();
                }
                window.refresh();
                let cop = cop_start.clone();
                let win_h = window.window_handle();
                br_start.spawn_to_gpui(
                    cx,
                    move |_| async move {
                        tokio::task::spawn_blocking(move || {
                            cop.reconfigure(rudmes_ai::CopilotConfig {
                                enabled: true,
                                binary_path: if binary.is_empty() {
                                    "copilot-language-server".to_string()
                                } else {
                                    binary
                                },
                                ..Default::default()
                            });
                            cop.sign_in_initiate()
                        })
                        .await
                        .map_err(|e| format!("Task join error: {e}"))
                        .and_then(|r| r.map_err(|e| e.to_string()))
                    },
                    move |res, cx| {
                        {
                            let mut g = ui_state.write();
                            g.busy = false;
                            match res {
                                Ok(rudmes_ai::SignInInitiateOutcome::AlreadySignedIn { user }) => {
                                    g.server_detected = true;
                                    g.signed_in_user = Some(user.clone());
                                    g.device_flow = None;
                                    g.status_text =
                                        format!("Already signed in to GitHub Copilot as @{user}");
                                }
                                Ok(rudmes_ai::SignInInitiateOutcome::DeviceFlow(df)) => {
                                    g.server_detected = true;
                                    g.device_flow = Some(CopilotDeviceCodeInfo {
                                        user_code: df.user_code.clone(),
                                        verification_uri: df.verification_uri.clone(),
                                        expires_in_secs: df.expires_in_secs,
                                    });
                                    g.status_text = format!(
                                        "Copy code {}, authorize on GitHub, then click Confirm Sign-In",
                                        df.user_code
                                    );
                                }
                                Err(err) => {
                                    g.status_text = err;
                                }
                            }
                        }
                        let _ = win_h.update(cx, |_, w, _| w.refresh());
                    },
                );
            })),
            sign_in_confirm: Some(Arc::new(move |binary, user_code, ui_state, window, cx| {
                {
                    let mut g = ui_state.write();
                    g.busy = true;
                    g.status_text = "Confirming GitHub Copilot authorization…".to_string();
                }
                window.refresh();
                let cop = cop_confirm.clone();
                let win_h = window.window_handle();
                br_confirm.spawn_to_gpui(
                    cx,
                    move |_| async move {
                        tokio::task::spawn_blocking(move || {
                            if !binary.is_empty() {
                                cop.reconfigure(rudmes_ai::CopilotConfig {
                                    enabled: true,
                                    binary_path: binary,
                                    ..Default::default()
                                });
                            }
                            cop.sign_in_confirm(&user_code)
                        })
                        .await
                        .map_err(|e| format!("Task join error: {e}"))
                        .and_then(|r| r.map_err(|e| e.to_string()))
                    },
                    move |res, cx| {
                        {
                            let mut g = ui_state.write();
                            g.busy = false;
                            match res {
                                Ok(rudmes_ai::CopilotAuthStatus::SignedIn { user }) => {
                                    g.server_detected = true;
                                    g.signed_in_user = Some(user.clone());
                                    g.device_flow = None;
                                    g.status_text =
                                        format!("Signed in to GitHub Copilot as @{user} — click Save AI Settings!");
                                }
                                Ok(rudmes_ai::CopilotAuthStatus::NotSignedIn) => {
                                    g.status_text =
                                        "Authorization still pending — complete on GitHub then click Confirm again.".to_string();
                                }
                                Ok(rudmes_ai::CopilotAuthStatus::Error(msg)) => {
                                    g.status_text = msg;
                                }
                                Err(err) => {
                                    g.status_text = err;
                                }
                            }
                        }
                        let _ = win_h.update(cx, |_, w, _| w.refresh());
                    },
                );
            })),
            sign_out: Some(Arc::new(move |ui_state, window, cx| {
                {
                    let mut g = ui_state.write();
                    g.busy = true;
                    g.status_text = "Signing out of GitHub Copilot…".to_string();
                }
                window.refresh();
                let cop = cop_out.clone();
                let win_h = window.window_handle();
                br_out.spawn_to_gpui(
                    cx,
                    move |_| async move {
                        tokio::task::spawn_blocking(move || {
                            let res = cop.sign_out();
                            cop.shutdown();
                            res
                        })
                        .await
                        .map_err(|e| format!("Task join error: {e}"))
                        .and_then(|r| r.map_err(|e| e.to_string()))
                    },
                    move |res, cx| {
                        {
                            let mut g = ui_state.write();
                            g.busy = false;
                            g.signed_in_user = None;
                            g.device_flow = None;
                            g.status_text = match res {
                                Ok(()) => "Signed out — Copilot subprocess stopped (0 MB)".into(),
                                Err(err) => err,
                            };
                        }
                        let _ = win_h.update(cx, |_, w, _| w.refresh());
                    },
                );
            })),
        }
    }
    #[cfg(not(feature = "ai"))]
    {
        CopilotAuthCallbacks::default()
    }
}

fn build_driver_registry() -> Arc<DriverRegistry> {
    let mut registry = DriverRegistry::new();
    registry.register(Arc::new(SqliteDriver::new()));
    registry.register(Arc::new(PostgresDriver::new()));
    registry.register(Arc::new(MySqlDriver::new()));
    #[cfg(feature = "tier2-duckdb")]
    registry.register(Arc::new(rudmes_driver_duckdb::DuckDbDriver::new()));
    #[cfg(feature = "tier2-mssql")]
    registry.register(Arc::new(rudmes_driver_mssql::MsSqlDriver::new()));
    #[cfg(feature = "tier2-mongo")]
    registry.register(Arc::new(rudmes_driver_mongo::MongoDriver::new()));
    #[cfg(feature = "tier2-redis")]
    registry.register(Arc::new(rudmes_driver_redis::RedisDriver::new()));
    #[cfg(feature = "tier2-clickhouse")]
    registry.register(Arc::new(rudmes_driver_clickhouse::ClickHouseDriver::new()));
    #[cfg(feature = "tier3-all")]
    for drv in rudmes_driver_tier3::enabled_tier3_drivers() {
        registry.register(drv);
    }
    Arc::new(registry)
}

fn parse_cli_files() -> Vec<String> {
    let mut files = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--smoke-exit-after-ms" {
            let _ = args.next();
            continue;
        }
        if arg.starts_with("--") {
            continue;
        }
        files.push(arg);
    }
    files
}

fn main() -> Result<()> {
    // Enable eager mimalloc page decommit so closed large result tabs immediately
    // return >85% of their `phys_footprint` back to macOS (`P3-20`).
    mimalloc::option_set(5, 1);
    mimalloc::option_set(15, 0);
    // Install process-wide rustls aws-lc-rs CryptoProvider before any driver opens TLS.
    rudmes_crypto::ensure_crypto_provider();
    crash::install_crash_reporter();
    let boot_start = Instant::now();
    let smoke_exit_ms = parse_smoke_exit_ms();
    let cli_files = parse_cli_files();
    let _logging_guard = logging::init_logging()?;

    let store = match StateStore::open_default() {
        Ok(store) => {
            tracing::info!(
                path = ?store.path(),
                version = ?store.schema_version().ok(),
                "opened local state store"
            );
            Some(store)
        }
        Err(err) => {
            tracing::warn!(error = %err, "continuing without persistent state store");
            None
        }
    };

    let catalog_store = CatalogStore::open_default().ok();
    let history_store = HistoryStore::open_default().ok();
    let datasource_store = DataSourceStore::open_default(None).ok();

    let keychain: Arc<dyn SecretStore> = Arc::new(KeychainStore::default());
    let secrets: Arc<dyn SecretStore> = match default_data_dir() {
        Ok(dir) => Arc::new(EncryptedVaultStore::new(
            dir.join("secrets.vault"),
            keychain.clone(),
            Some(keychain),
        )),
        Err(_) => keychain,
    };
    let registry = build_driver_registry();
    let (tofu_tx, tofu_rx) = tokio::sync::mpsc::unbounded_channel::<(
        HostKeyChallenge,
        std::sync::mpsc::SyncSender<HostKeyDecision>,
    )>();
    let conn_manager = Arc::new(ConnectionManager::new(registry, secrets.clone()));
    conn_manager.set_default_host_key_prompt(Arc::new(move |challenge| {
        let (reply_tx, reply_rx) = std::sync::mpsc::sync_channel(1);
        if tofu_tx.send((challenge, reply_tx)).is_err() {
            return HostKeyDecision::Reject;
        }
        let wait_reply = || reply_rx.recv().unwrap_or(HostKeyDecision::Reject);
        if matches!(
            tokio::runtime::Handle::try_current().map(|h| h.runtime_flavor()),
            Ok(tokio::runtime::RuntimeFlavor::MultiThread)
        ) {
            tokio::task::block_in_place(wait_reply)
        } else {
            wait_reply()
        }
    }));
    let tofu_rx_slot = Arc::new(parking_lot::Mutex::new(Some(tofu_rx)));
    let introspector = catalog_store
        .clone()
        .map(|cat| Arc::new(IntrospectionOrchestrator::new(cat)));

    let bridge = TokioBridge::new()?;
    #[cfg(feature = "ai")]
    let copilot_manager = {
        let initial_ai = resolve_live_ai_settings(store.as_ref());
        let mgr = Arc::new(rudmes_ai::CopilotManager::new(to_copilot_config(
            &initial_ai,
        )));
        let reaper_mgr = mgr.clone();
        // Zero-cost 60s idle reaper: kills Copilot LSP subprocess automatically after idle timeout.
        let _ = bridge.spawn_cancellable(move |token| async move {
            loop {
                tokio::select! {
                    () = token.cancelled() => break,
                    () = tokio::time::sleep(Duration::from_secs(60)) => {
                        if reaper_mgr.reap_if_idle(Instant::now()) {
                            tracing::info!("Copilot LSP stopped automatically after idle timeout");
                        }
                    }
                }
            }
        });
        mgr
    };
    let saved_window = store
        .as_ref()
        .and_then(|s| s.load_window_state().ok().flatten())
        .unwrap_or_default();
    let saved_theme = store
        .as_ref()
        .and_then(|s| s.get_setting::<String>("theme_mode").ok().flatten());

    let app = gpui_platform::application().with_assets(gpui_kit_assets::Assets);
    let bridge_for_quit = bridge.clone();
    let store_for_quit = store.clone();
    let hist_for_quit = history_store.clone();
    let manager_for_quit = conn_manager.clone();
    #[cfg(feature = "ai")]
    let copilot_for_quit = copilot_manager.clone();

    // Background idle connection reaper (checks every 60s; never touches active manual
    // transactions and cancels immediately on graceful shutdown).
    {
        let mgr_reaper = manager_for_quit.clone();
        let _ = bridge_for_quit.spawn_cancellable(move |token| async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(60));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await; // skip immediate tick at startup
            loop {
                tokio::select! {
                    biased;
                    () = token.cancelled() => break,
                    _ = ticker.tick() => {
                        let _ = mgr_reaper.reap_idle_sessions().await;
                    }
                }
            }
        });
    }

    app.run(move |cx| {
        gpui_component::init(cx);
        cx.bind_keys(default_key_bindings());
        cx.set_menus(build_app_menus());

        cx.on_app_quit({
            let bridge = bridge_for_quit.clone();
            let store = store_for_quit.clone();
            let hist = hist_for_quit.clone();
            let manager = manager_for_quit.clone();
            #[cfg(feature = "ai")]
            let copilot = copilot_for_quit.clone();
            move |_| {
                tracing::info!(
                    active_tasks = bridge.active_task_count(),
                    active_conns = manager.active_connection_count(),
                    "graceful shutdown: cancelling tasks and closing DB/SSH sessions"
                );
                bridge.cancel_all();
                #[cfg(feature = "ai")]
                copilot.shutdown();
                let mgr = manager.clone();
                let st = store.clone();
                let hst = hist.clone();
                async move {
                    mgr.shutdown_all().await;
                    if let Some(store) = st
                        && let Err(err) = store.checkpoint_wal()
                    {
                        tracing::warn!(error = %err, "failed to checkpoint state WAL on quit");
                    }
                    if let Some(history) = hst
                        && let Err(err) = history.checkpoint_wal()
                    {
                        tracing::warn!(error = %err, "failed to checkpoint history WAL on quit");
                    }
                }
            }
        })
        .detach();

        cx.on_window_closed(|cx, _id| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let initial_mode = match saved_theme.as_deref() {
            Some("dark") => ThemeMode::Dark,
            Some("light") => ThemeMode::Light,
            _ => ThemeMode::from(cx.window_appearance()),
        };
        apply_rudmes_theme(initial_mode, None, cx);

        let bounds = Bounds::centered(
            None,
            size(px(saved_window.width), px(saved_window.height)),
            cx,
        );
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(760.0), px(520.0))),
            ..TitleBar::window_options()
        };

        let store_for_win = store.clone();
        let bridge_for_smoke = bridge.clone();
        let bridge_for_hooks = bridge.clone();
        let ds_store_for_hooks = datasource_store.clone();
        let cat_store_for_hooks = catalog_store.clone();
        let hist_store_for_hooks = history_store.clone();
        let secrets_for_hooks = secrets.clone();
        let manager_for_hooks = conn_manager.clone();
        let introspector_for_hooks = introspector.clone();
        let tofu_rx_for_win = tofu_rx_slot.clone();
        #[cfg(feature = "ai")]
        let copilot_for_hooks = copilot_manager.clone();

        cx.open_window(options, move |window, cx| {
            if let Some(mut tofu_rx) = tofu_rx_for_win.lock().take() {
                let win_handle = window.window_handle();
                cx.spawn(async move |cx: &mut gpui::AsyncApp| {
                    while let Some((challenge, reply_tx)) = tofu_rx.recv().await {
                        let opened = win_handle.update(cx, |_, window, cx| {
                            open_ssh_tofu_dialog(
                                challenge.host,
                                challenge.port,
                                challenge.algorithm,
                                challenge.fingerprint_sha256,
                                Rc::new(move |choice| {
                                    let decision = match choice {
                                        TofuChoice::AcceptOnce => HostKeyDecision::AcceptOnce,
                                        TofuChoice::AcceptAndSave => HostKeyDecision::AcceptAndSave,
                                        TofuChoice::Reject => HostKeyDecision::Reject,
                                    };
                                    let _ = reply_tx.send(decision);
                                }),
                                window,
                                cx,
                            );
                        });
                        if opened.is_err() {
                            break;
                        }
                    }
                })
                .detach();
            }
            let mgr_active = manager_for_hooks.clone();
            let mgr_conn = manager_for_hooks.clone();
            let mgr_svc = manager_for_hooks.clone();
            let mgr_tx = manager_for_hooks.clone();
            let mgr_qtx = manager_for_hooks.clone();
            let mgr_reset = manager_for_hooks.clone();
            let ds_save = ds_store_for_hooks.clone();
            let sec_save = secrets_for_hooks.clone();
            let ds_del = ds_store_for_hooks.clone();
            let cat_del = cat_store_for_hooks.clone();
            let sec_del = secrets_for_hooks.clone();
            let mgr_del = manager_for_hooks.clone();
            let br_del = bridge_for_hooks.clone();
            let br_qtx = bridge_for_hooks.clone();

            let br_test = bridge_for_hooks.clone();
            let mgr_test = manager_for_hooks.clone();
            let br_ref = bridge_for_hooks.clone();
            let mgr_ref = manager_for_hooks.clone();
            let cat_ref = cat_store_for_hooks.clone();
            let intro_ref = introspector_for_hooks.clone();
            let br_demo = bridge_for_hooks.clone();
            let mgr_demo = manager_for_hooks.clone();
            let ds_demo = ds_store_for_hooks.clone();
            let intro_demo = introspector_for_hooks.clone();
            let br_exec = bridge_for_hooks.clone();
            let mgr_exec = manager_for_hooks.clone();
            let active_execs = ActiveExecutions::default();
            let execs_for_run = active_execs.clone();
            let execs_for_cancel = active_execs.clone();
            let execs_for_force = active_execs;
            let br_fetch = bridge_for_hooks.clone();
            let mgr_fetch = manager_for_hooks.clone();
            let br_exp = bridge_for_hooks.clone();
            let mgr_exp = manager_for_hooks.clone();
            let br_cancel = bridge_for_hooks.clone();
            let mgr_cancel = manager_for_hooks.clone();
            let br_force = bridge_for_hooks.clone();
            let mgr_force = manager_for_hooks.clone();
            let br_dump = bridge_for_hooks.clone();
            let mgr_dump = manager_for_hooks.clone();
            let active_dumps = ActiveDumps::default();
            let dumps_for_run = active_dumps.clone();
            let dumps_for_cancel = active_dumps;
            let br_btx = bridge_for_hooks.clone();
            let mgr_btx = manager_for_hooks.clone();
            let br_ctx = bridge_for_hooks.clone();
            let mgr_ctx = manager_for_hooks.clone();
            let br_rtx = bridge_for_hooks.clone();
            let mgr_rtx = manager_for_hooks.clone();
            let br_disc = bridge_for_hooks.clone();
            let mgr_disc = manager_for_hooks.clone();

            let hooks = ShellHooks {
                read_rss_mb: Arc::new(memory::current_rss_mb),
                reclaim_memory: Arc::new(memory::reclaim_os_memory),
                active_connections: Arc::new(move || mgr_active.active_connection_count()),
                is_ds_connected: Arc::new(move |ds_id| {
                    matches!(
                        mgr_conn.session_state(ds_id),
                        SessionState::Ready | SessionState::Executing | SessionState::InTransaction
                    )
                }),
                is_ds_introspecting: {
                    let o = introspector_for_hooks.clone();
                    Arc::new(move |id| o.as_ref().is_some_and(|orch| orch.is_in_flight(id)))
                },
                list_services: Arc::new(move || {
                    mgr_svc
                        .session_snapshots()
                        .into_iter()
                        .map(|s| ServiceRow {
                            ds_id: s.ds_id,
                            ds_name: s.ds_name,
                            state_label: s.state.label().to_string(),
                            in_transaction: s.in_transaction,
                            is_broken: s.state == SessionState::Broken,
                            read_only: s.read_only,
                            last_error: s.last_error,
                        })
                        .collect()
                }),
                uncommitted_tx_count: Arc::new(move || {
                    mgr_tx
                        .session_snapshots()
                        .into_iter()
                        .filter(|s| s.in_transaction)
                        .count()
                }),
                request_quit: Arc::new(|cx| cx.quit()),
                quit_with_tx: Some(Arc::new(move |choice, cx| {
                    let mgr = mgr_qtx.clone();
                    br_qtx.spawn_to_gpui(
                        cx,
                        move |_| async move {
                            for snap in mgr.session_snapshots() {
                                if snap.in_transaction {
                                    match choice {
                                        QuitChoice::CommitAndQuit => {
                                            let _ = mgr.commit(snap.ds_id).await;
                                        }
                                        QuitChoice::RollbackAndQuit => {
                                            let _ = mgr.rollback(snap.ds_id).await;
                                        }
                                        QuitChoice::Cancel => return,
                                    }
                                }
                            }
                        },
                        |(), cx| cx.update(|cx| cx.quit()),
                    );
                })),
                parse_url: Arc::new(|raw| parse_connection_url(raw).map_err(|e| e.to_string())),
                save_datasource: Arc::new(move |mut req| {
                    let store = ds_save
                        .as_ref()
                        .ok_or_else(|| "Data source store unavailable".to_string())?;
                    if let Some(pw) = req.password.take() {
                        let key_id = default_secret_key_id(req.config.id, "db");
                        sec_save
                            .set_secret(&key_id, &pw)
                            .map_err(|e| e.to_string())?;
                        req.config.secret_key_id = Some(key_id);
                    }
                    if let Some(ssh_pw) = req.ssh_secret.take()
                        && let Some(ssh) = req.config.ssh.as_mut()
                    {
                        let key_id = default_secret_key_id(req.config.id, "ssh");
                        sec_save
                            .set_secret(&key_id, &ssh_pw)
                            .map_err(|e| e.to_string())?;
                        ssh.secret_key_id = Some(key_id);
                    }
                    store
                        .upsert(req.scope, &req.config)
                        .map_err(|e| e.to_string())?;
                    Ok(req.config)
                }),
                delete_datasource: Arc::new(move |ds_id| {
                    if let Some(store) = &ds_del {
                        let _ = store.remove(ds_id);
                    }
                    if let Some(cat) = &cat_del {
                        let _ = cat.forget_datasource(ds_id);
                    }
                    let _ = sec_del.delete_secret(&default_secret_key_id(ds_id, "db"));
                    let _ = sec_del.delete_secret(&default_secret_key_id(ds_id, "ssh"));
                    let mgr = mgr_del.clone();
                    let _ = br_del.spawn_cancellable(move |_| async move {
                        mgr.disconnect(ds_id).await;
                    });
                    Ok(())
                }),
                test_connection: Arc::new(move |cfg, pw, ssh_pw, out, window, cx| {
                    let mgr = mgr_test.clone();
                    let window_handle = window.window_handle();
                    br_test.spawn_to_gpui(
                        cx,
                        move |_| async move {
                            mgr.test_connection(&cfg, pw, ssh_pw, None).await
                        },
                        move |res, cx| {
                            *out.write() = Some(match res {
                                Ok(diag) => ConnectionTestResult {
                                    ok: true,
                                    summary: format!(
                                        "Connected: {} • {:.1} ms{}",
                                        diag.server_version,
                                        diag.latency_ms,
                                        if diag.tls_active { " • TLS" } else { "" }
                                    ),
                                    remediation: None,
                                },
                                Err(err) => ConnectionTestResult {
                                    ok: false,
                                    summary: err.message,
                                    remediation: err.remediation,
                                },
                            });
                            let _ = window_handle.update(cx, |_, window, _| window.refresh());
                        },
                    );
                }),
                refresh_datasource: intro_ref.clone().map(|orch| {
                    let hook: rudmes_ui::shell::RefreshDataSourceHook =
                        Arc::new(move |cfg, done, cx| {
                            let mgr = mgr_ref.clone();
                            let orch = orch.clone();
                            let ds_id = cfg.id;
                            let ds_name = cfg.name.clone();
                            if orch.is_in_flight(ds_id) {
                                cx.defer(move |cx| {
                                    done(
                                        RefreshResult {
                                            ds_id,
                                            ds_name: ds_name.clone(),
                                            ok: true,
                                            message: format!(
                                                "Introspection already running for '{ds_name}'"
                                            ),
                                        },
                                        cx,
                                    );
                                });
                                return;
                            }
                            let ds_is_prod = cfg.env_tag.is_production();
                            let cat_after = cat_ref.clone();
                            br_ref.spawn_to_gpui(
                                cx,
                                move |_| async move {
                                    let meta_session = mgr.open_metadata_session(&cfg).await?;
                                    let driver = mgr.driver(cfg.dialect)?;
                                    let res = orch
                                        .introspect_all(
                                            &cfg,
                                            driver.as_ref(),
                                            meta_session.handle(),
                                        )
                                        .await;
                                    meta_session.close().await;
                                    res
                                },
                                move |res, cx| {
                                    let payload = match res {
                                        Ok(0) => {
                                            let (vis, total) = cat_after
                                                .as_ref()
                                                .and_then(|c| c.count_schemas(ds_id).ok())
                                                .unwrap_or((0, 0));
                                            let message = if vis == 0 && total > 0 {
                                                format!(
                                                    "Found {total} schemas for '{ds_name}' — click 0/{total} to select schemas"
                                                )
                                            } else if ds_is_prod {
                                                format!(
                                                    "Synced schemas for '{ds_name}' (PROD lazy mode — expand a schema to load tables)"
                                                )
                                            } else {
                                                format!(
                                                    "Introspected '{ds_name}': 0 objects cached"
                                                )
                                            };
                                            RefreshResult {
                                                ds_id,
                                                ds_name: ds_name.clone(),
                                                ok: true,
                                                message,
                                            }
                                        }
                                        Ok(count) => RefreshResult {
                                            ds_id,
                                            ds_name: ds_name.clone(),
                                            ok: true,
                                            message: format!(
                                                "Introspected '{ds_name}': {count} objects cached"
                                            ),
                                        },
                                        Err(err) => RefreshResult {
                                            ds_id,
                                            ds_name: ds_name.clone(),
                                            ok: false,
                                            message: format!("Refresh '{ds_name}' failed: {err}"),
                                        },
                                    };
                                    cx.update(|cx| done(payload, cx));
                                },
                            );
                        });
                    hook
                }),
                introspect_schema: intro_ref.clone().map(|orch| {
                    let mgr_schema = manager_for_hooks.clone();
                    let br_schema = bridge_for_hooks.clone();
                    let hook: rudmes_ui::shell::IntrospectSchemaHook =
                        Arc::new(move |cfg, schema_name, done, cx| {
                            let mgr = mgr_schema.clone();
                            let orch = orch.clone();
                            let ds_id = cfg.id;
                            let ds_name = cfg.name.clone();
                            let s_for_msg = schema_name.clone();
                            br_schema.spawn_to_gpui(
                                cx,
                                move |_| async move {
                                    let meta_session = mgr.open_metadata_session(&cfg).await?;
                                    let driver = mgr.driver(cfg.dialect)?;
                                    let res = orch
                                        .introspect_schema(
                                            &cfg,
                                            driver.as_ref(),
                                            meta_session.handle(),
                                            &schema_name,
                                        )
                                        .await;
                                    meta_session.close().await;
                                    res
                                },
                                move |res, cx| {
                                    let payload = match res {
                                        Ok(count) => RefreshResult {
                                            ds_id,
                                            ds_name: ds_name.clone(),
                                            ok: true,
                                            message: format!(
                                                "Loaded schema '{s_for_msg}' ({count} objects)"
                                            ),
                                        },
                                        Err(err) => RefreshResult {
                                            ds_id,
                                            ds_name: ds_name.clone(),
                                            ok: false,
                                            message: format!(
                                                "Schema '{s_for_msg}' detail load failed: {err}"
                                            ),
                                        },
                                    };
                                    cx.update(|cx| done(payload, cx));
                                },
                            );
                        });
                    hook
                }),
                discover_schemas: intro_ref.map(|orch| {
                    let mgr_disc = manager_for_hooks.clone();
                    let br_disc = bridge_for_hooks.clone();
                    let hook: rudmes_ui::shell::DiscoverSchemasHook =
                        Arc::new(move |cfg, done, cx| {
                            let mgr = mgr_disc.clone();
                            let orch = orch.clone();
                            br_disc.spawn_to_gpui(
                                cx,
                                move |_| async move {
                                    let meta_session = mgr
                                        .open_metadata_session(&cfg)
                                        .await
                                        .map_err(|e| e.to_string())?;
                                    let driver =
                                        mgr.driver(cfg.dialect).map_err(|e| e.to_string())?;
                                    let res = orch
                                        .discover_schemas_only(
                                            &cfg,
                                            driver.as_ref(),
                                            meta_session.handle(),
                                        )
                                        .await
                                        .map_err(|e| e.to_string());
                                    meta_session.close().await;
                                    res
                                },
                                move |res, cx| {
                                    cx.update(|cx| done(res, cx));
                                },
                            );
                        });
                    hook
                }),
                seed_demo_db: intro_demo.map(|orch| {
                    let hook: rudmes_ui::shell::SeedDemoDbHook = Arc::new(move |done, cx| {
                        let mgr = mgr_demo.clone();
                        let ds_store = ds_demo.clone();
                        let orch = orch.clone();
                        br_demo.spawn_to_gpui(
                            cx,
                            move |_| async move {
                                let dir = default_data_dir().map_err(|e| e.to_string())?;
                                let db_path = dir.join("demo.sqlite");
                                let mut cfg =
                                    DataSourceConfig::new("Demo SQLite", DialectId::Sqlite);
                                cfg.file_path = Some(db_path.to_string_lossy().into_owned());
                                cfg.folder = Some("Samples".to_string());

                                let session = mgr
                                    .ensure_connected(&cfg, None)
                                    .await
                                    .map_err(|e| e.to_string())?;
                                seed_demo_database(session.as_ref())
                                    .await
                                    .map_err(|e| e.to_string())?;
                                let _ = rudmes_storage::ensure_secure_file(&db_path);
                                let driver =
                                    mgr.driver(cfg.dialect).map_err(|e| e.to_string())?;
                                let _ = orch
                                    .introspect_all(&cfg, driver.as_ref(), session.as_ref())
                                    .await
                                    .map_err(|e| e.to_string())?;

                                if let Some(store) = ds_store {
                                    store
                                        .upsert(rudmes_storage::DataSourceScope::Global, &cfg)
                                        .map_err(|e| e.to_string())?;
                                }
                                Ok(cfg)
                            },
                            move |res, cx| cx.update(|cx| done(res, cx)),
                        );
                    });
                    hook
                }),
                execute_sql: Some(Arc::new(move |cfg, sql, params, mut done, cx| {
                    let mgr = mgr_exec.clone();
                    let exec_reg = execs_for_run.clone();
                    let title = extract_result_tab_title(&sql);
                    let sql_for_task = sql.clone();
                    let title_for_task = title.clone();
                    let ds_id = cfg.id;
                    let timeout_secs = cfg.effective_query_timeout_secs();
                    br_exec.spawn_stream_to_gpui(
                        cx,
                        16,
                        move |bridge_token, ui_tx| async move {
                            let t0 = Instant::now();
                            let tokens = exec_reg.register(ds_id);
                            let _exec_guard = ActiveExecGuard {
                                registry: exec_reg.clone(),
                                ds_id,
                            };

                            let (batch_tx, mut batch_rx) = tokio::sync::mpsc::channel(16);
                            let mgr_stream = mgr.clone();
                            let cfg_stream = cfg.clone();
                            let sql_stream = sql_for_task.clone();
                            let mut producer = tokio::spawn(async move {
                                mgr_stream
                                    .execute_stream_with_timeout(
                                        &cfg_stream,
                                        &sql_stream,
                                        &params,
                                        Some(timeout_secs),
                                        batch_tx,
                                        None,
                                    )
                                    .await
                            });

                            let deadline_fut = async {
                                if timeout_secs > 0 {
                                    tokio::time::sleep(Duration::from_secs(timeout_secs)).await;
                                } else {
                                    std::future::pending::<()>().await;
                                }
                            };
                            tokio::pin!(deadline_fut);

                            let mut first_batch = true;
                            let mut saw_done = false;
                            let mut exec_ms = 0.0;
                            let mut last_affected = None;
                            let mut timed_out = false;
                            let mut cancelled = false;
                            let mut force_stopped = false;

                            loop {
                                tokio::select! {
                                    biased;
                                    () = tokens.force.cancelled() => {
                                        cancelled = true;
                                        force_stopped = true;
                                        producer.abort();
                                        break;
                                    }
                                    () = tokens.soft.cancelled() => {
                                        cancelled = true;
                                        let _ = mgr.cancel_query(ds_id).await;
                                        // Give the server up to 4s to unwind gracefully; escalate to
                                        // Tier-2 force interrupt if still stuck or Force Stop clicked.
                                        tokio::select! {
                                            _ = &mut producer => {}
                                            () = tokens.force.cancelled() => {
                                                force_stopped = true;
                                                producer.abort();
                                            }
                                            () = tokio::time::sleep(Duration::from_secs(4)) => {
                                                force_stopped = true;
                                                producer.abort();
                                                let _ = mgr.force_interrupt(ds_id).await;
                                            }
                                        }
                                        break;
                                    }
                                    () = bridge_token.cancelled() => {
                                        cancelled = true;
                                        producer.abort();
                                        let _ = mgr.cancel_query(ds_id).await;
                                        break;
                                    }
                                    () = &mut deadline_fut => {
                                        timed_out = true;
                                        let _ = mgr.cancel_query(ds_id).await;
                                        // 4s grace window for server-side cancel before escalating.
                                        tokio::select! {
                                            _ = &mut producer => {}
                                            () = tokens.force.cancelled() => {
                                                force_stopped = true;
                                                producer.abort();
                                            }
                                            () = tokio::time::sleep(Duration::from_secs(4)) => {
                                                force_stopped = true;
                                                producer.abort();
                                                let _ = mgr.force_interrupt(ds_id).await;
                                            }
                                        }
                                        break;
                                    }
                                    maybe_item = batch_rx.recv() => {
                                        let Some(item) = maybe_item else {
                                            break;
                                        };
                                        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
                                        if first_batch {
                                            exec_ms = elapsed_ms;
                                        }
                                        let fetch_ms = (elapsed_ms - exec_ms).max(0.0);
                                        match item {
                                            Ok(batch) => {
                                                saw_done = batch.done;
                                                if batch.affected_rows.is_some() {
                                                    last_affected = batch.affected_rows;
                                                }
                                                let outcome = QueryRunOutcome {
                                                    title: title_for_task.clone(),
                                                    sql: sql_for_task.clone(),
                                                    columns: batch
                                                        .columns
                                                        .into_iter()
                                                        .map(|c| c.name)
                                                        .collect(),
                                                    rows: batch
                                                        .rows
                                                        .into_iter()
                                                        .map(|row| {
                                                            row.into_iter()
                                                                .map(|v| v.to_display_string())
                                                                .collect()
                                                        })
                                                        .collect(),
                                                    affected_rows: batch.affected_rows,
                                                    exec_ms,
                                                    fetch_ms,
                                                    error: None,
                                                    error_location: None,
                                                    timed_out: false,
                                                    cancelled: false,
                                                    is_append: !first_batch,
                                                    is_done: batch.done,
                                                };
                                                first_batch = false;
                                                if ui_tx.send(outcome).await.is_err() {
                                                    producer.abort();
                                                    return;
                                                }
                                            }
                                            Err(err) => {
                                                let _ = ui_tx
                                                    .send(QueryRunOutcome {
                                                        title: "Error".into(),
                                                        sql: sql_for_task.clone(),
                                                        columns: Vec::new(),
                                                        rows: Vec::new(),
                                                        affected_rows: None,
                                                        exec_ms: elapsed_ms,
                                                        fetch_ms: 0.0,
                                                        error: Some(err.message),
                                                        error_location: err.location,
                                                        timed_out: false,
                                                        cancelled: false,
                                                        is_append: false,
                                                        is_done: true,
                                                    })
                                                    .await;
                                                return;
                                            }
                                        }
                                    }
                                }
                            }

                            if timed_out {
                                let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
                                let note = if force_stopped {
                                    format!(
                                        "Query auto-stopped after {timeout_secs}s threshold — server did not respond to soft cancel, session was force-interrupted to prevent DB server locks."
                                    )
                                } else {
                                    format!(
                                        "Query auto-stopped after {timeout_secs}s threshold (server-side cancel sent — no lingering lock)."
                                    )
                                };
                                let _ = ui_tx
                                    .send(QueryRunOutcome {
                                        title: format!("Timeout ({timeout_secs}s)"),
                                        sql: sql_for_task,
                                        columns: Vec::new(),
                                        rows: Vec::new(),
                                        affected_rows: None,
                                        exec_ms: elapsed_ms,
                                        fetch_ms: 0.0,
                                        error: Some(note),
                                        error_location: None,
                                        timed_out: true,
                                        cancelled: false,
                                        is_append: false,
                                        is_done: true,
                                    })
                                    .await;
                                return;
                            }

                            if cancelled {
                                let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
                                let msg = if force_stopped {
                                    format!(
                                        "Query force-stopped after {:.1}s (connection terminated cleanly).",
                                        elapsed_ms / 1000.0
                                    )
                                } else {
                                    format!(
                                        "Query stopped by user after {:.1}s (server-side cancel sent).",
                                        elapsed_ms / 1000.0
                                    )
                                };
                                let _ = ui_tx
                                    .send(QueryRunOutcome {
                                        title: "Stopped".into(),
                                        sql: sql_for_task,
                                        columns: Vec::new(),
                                        rows: Vec::new(),
                                        affected_rows: None,
                                        exec_ms: elapsed_ms,
                                        fetch_ms: 0.0,
                                        error: Some(msg),
                                        error_location: None,
                                        timed_out: false,
                                        cancelled: true,
                                        is_append: false,
                                        is_done: true,
                                    })
                                    .await;
                                return;
                            }

                            match producer.await {
                                Ok(Ok(())) if !saw_done => {
                                    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
                                    if first_batch {
                                        exec_ms = elapsed_ms;
                                    }
                                    let _ = ui_tx
                                        .send(QueryRunOutcome {
                                            title: title_for_task,
                                            sql: sql_for_task,
                                            columns: Vec::new(),
                                            rows: Vec::new(),
                                            affected_rows: last_affected,
                                            exec_ms,
                                            fetch_ms: (elapsed_ms - exec_ms).max(0.0),
                                            error: None,
                                            error_location: None,
                                            timed_out: false,
                                            cancelled: false,
                                            is_append: !first_batch,
                                            is_done: true,
                                        })
                                        .await;
                                }
                                Ok(Err(err)) => {
                                    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
                                    let lower = err.message.to_ascii_lowercase();
                                    let server_timed_out = timeout_secs > 0
                                        && (lower.contains("max_execution_time")
                                            || lower.contains("maximum statement execution time")
                                            || lower.contains("statement timeout"));
                                    let _ = ui_tx
                                        .send(QueryRunOutcome {
                                            title: if server_timed_out {
                                                format!("Timeout ({timeout_secs}s)")
                                            } else {
                                                "Error".into()
                                            },
                                            sql: sql_for_task,
                                            columns: Vec::new(),
                                            rows: Vec::new(),
                                            affected_rows: None,
                                            exec_ms: elapsed_ms,
                                            fetch_ms: 0.0,
                                            error: Some(err.message),
                                            error_location: err.location,
                                            timed_out: server_timed_out,
                                            cancelled: false,
                                            is_append: false,
                                            is_done: true,
                                        })
                                        .await;
                                }
                                Err(join_err) if !join_err.is_cancelled() => {
                                    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
                                    let _ = ui_tx
                                        .send(QueryRunOutcome {
                                            title: "Error".into(),
                                            sql: sql_for_task,
                                            columns: Vec::new(),
                                            rows: Vec::new(),
                                            affected_rows: None,
                                            exec_ms: elapsed_ms,
                                            fetch_ms: 0.0,
                                            error: Some(format!("Query task failed: {join_err}")),
                                            error_location: None,
                                            timed_out: false,
                                            cancelled: false,
                                            is_append: false,
                                            is_done: true,
                                        })
                                        .await;
                                }
                                _ => {}
                            }
                        },
                        move |outcome, cx| {
                            cx.update(|cx| done(outcome, cx));
                        },
                    );
                })),
                fetch_store: Some(Arc::new(move |cfg, sql, done, cx| {
                    let mgr = mgr_fetch.clone();
                    br_fetch.spawn_to_gpui(
                        cx,
                        move |_| async move {
                            let (tx, mut rx) = tokio::sync::mpsc::channel(16);
                            let mgr_s = mgr.clone();
                            let cfg_s = cfg.clone();
                            let sql_s = sql.clone();
                            let producer = tokio::spawn(async move {
                                mgr_s.execute_stream(&cfg_s, &sql_s, &[], tx, None).await
                            });
                            let mut store: Option<ChunkedColumnStore> = None;
                            while let Some(item) = rx.recv().await {
                                match item {
                                    Ok(batch) => {
                                        let st = store.get_or_insert_with(|| {
                                            ChunkedColumnStore::new(batch.columns)
                                        });
                                        let _ = st.push_rows(&batch.rows);
                                    }
                                    Err(err) => return Err(err.message),
                                }
                            }
                            match producer.await {
                                Ok(Ok(())) => Ok(Arc::new(
                                    store.unwrap_or_else(|| ChunkedColumnStore::new(Vec::new())),
                                )),
                                Ok(Err(err)) => Err(err.message),
                                Err(e) => Err(format!("Stream task failed: {e}")),
                            }
                        },
                        move |res, cx| cx.update(|cx| done(res, cx)),
                    );
                })),
                explain_sql: Some(Arc::new(move |cfg, sql, analyze, done, cx| {
                    let mgr = mgr_exp.clone();
                    br_exp.spawn_to_gpui(
                        cx,
                        move |_| async move {
                            mgr.explain_sql(&cfg, &sql, analyze)
                                .await
                                .map(explain_to_view)
                                .map_err(|e| e.message)
                        },
                        move |res, cx| cx.update(|cx| done(res, cx)),
                    );
                })),
                cancel_query: Some(Arc::new(move |ds_id, done, cx| {
                    let mgr = mgr_cancel.clone();
                    execs_for_cancel.cancel_soft(ds_id);
                    br_cancel.spawn_to_gpui(
                        cx,
                        move |_| async move {
                            mgr.cancel_query(ds_id).await.map_err(|e| e.to_string())
                        },
                        move |res, cx| cx.update(|cx| done(res, cx)),
                    );
                })),
                force_stop_query: Some(Arc::new(move |ds_id, done, cx| {
                    let mgr = mgr_force.clone();
                    execs_for_force.cancel_force(ds_id);
                    br_force.spawn_to_gpui(
                        cx,
                        move |_| async move {
                            mgr.force_interrupt(ds_id).await.map_err(|e| e.to_string())
                        },
                        move |res, cx| cx.update(|cx| done(res, cx)),
                    );
                })),
                dump_database: Some(Arc::new(move |cfg, opts, mut on_progress, cx| {
                    let mgr = mgr_dump.clone();
                    let dumps_reg = dumps_for_run.clone();
                    let ds_id = cfg.id;
                    br_dump.spawn_stream_to_gpui(
                        cx,
                        16,
                        move |bridge_token, ui_tx| async move {
                            let start = Instant::now();
                            let dump_cancel = bridge_token.child_token();
                            let seq = dumps_reg.register(ds_id, dump_cancel.clone());
                            let _guard = ActiveDumpGuard {
                                registry: dumps_reg,
                                ds_id,
                                seq,
                            };
                            let out_path = opts.output_path.clone();

                            let make_err =
                                |err_msg: String, out: std::path::PathBuf| DumpProgress {
                                    stage: "Dump failed".to_string(),
                                    current_table: None,
                                    table_index: 0,
                                    total_tables: 0,
                                    rows_written: 0,
                                    bytes_written: 0,
                                    elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
                                    done: true,
                                    cancelled: false,
                                    error: Some(err_msg),
                                    output_path: out,
                                };

                            match opts.engine {
                                DumpEngine::BuiltInSql => {
                                    let _ = ui_tx
                                        .send(DumpProgress {
                                            stage: "Opening isolated read-only snapshot…"
                                                .to_string(),
                                            current_table: None,
                                            table_index: 0,
                                            total_tables: 0,
                                            rows_written: 0,
                                            bytes_written: 0,
                                            elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
                                            done: false,
                                            cancelled: false,
                                            error: None,
                                            output_path: out_path.clone(),
                                        })
                                        .await;

                                    let session = match mgr.open_dump_session(&cfg).await {
                                        Ok(s) => s,
                                        Err(err) => {
                                            let _ = ui_tx
                                                .send(make_err(err.message, out_path))
                                                .await;
                                            return;
                                        }
                                    };
                                    let driver = match mgr.driver(cfg.dialect) {
                                        Ok(d) => d,
                                        Err(err) => {
                                            session.close().await;
                                            let _ = ui_tx
                                                .send(make_err(err.message, out_path))
                                                .await;
                                            return;
                                        }
                                    };

                                    let res = run_builtin_sql_dump(
                                        &cfg,
                                        driver.as_ref(),
                                        session.handle(),
                                        &opts,
                                        dump_cancel,
                                        ui_tx.clone(),
                                    )
                                    .await;
                                    session.close().await;

                                    if let Err(err) = res {
                                        let _ = ui_tx.send(make_err(err.message, out_path)).await;
                                    }
                                }
                                DumpEngine::NativeCli => {
                                    let _ = ui_tx
                                        .send(DumpProgress {
                                            stage: "Preparing secure CLI endpoint…".to_string(),
                                            current_table: None,
                                            table_index: 0,
                                            total_tables: 0,
                                            rows_written: 0,
                                            bytes_written: 0,
                                            elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
                                            done: false,
                                            cancelled: false,
                                            error: None,
                                            output_path: out_path.clone(),
                                        })
                                        .await;

                                    let endpoint = match mgr.prepare_cli_endpoint(&cfg).await {
                                        Ok(ep) => ep,
                                        Err(err) => {
                                            let _ = ui_tx
                                                .send(make_err(err.message, out_path))
                                                .await;
                                            return;
                                        }
                                    };
                                    let prepared = match prepare_dump_command_with_options(
                                        &cfg,
                                        endpoint.password.as_ref(),
                                        &endpoint.effective_host,
                                        endpoint.effective_port,
                                        &opts,
                                    ) {
                                        Ok(cmd) => cmd,
                                        Err(err) => {
                                            endpoint.close().await;
                                            let _ = ui_tx
                                                .send(make_err(err.message, out_path))
                                                .await;
                                            return;
                                        }
                                    };
                                    let res = run_cli_dump(
                                        prepared,
                                        out_path.clone(),
                                        dump_cancel,
                                        ui_tx.clone(),
                                    )
                                    .await;
                                    endpoint.close().await;

                                    if let Err(err) = res {
                                        let _ = ui_tx.send(make_err(err.message, out_path)).await;
                                    }
                                }
                            }
                        },
                        move |prog, cx| {
                            cx.update(|cx| on_progress(prog, cx));
                        },
                    );
                })),
                cancel_dump: Some(Arc::new(move |ds_id, _cx| {
                    dumps_for_cancel.cancel(ds_id);
                })),
                begin_tx: Some(Arc::new(move |cfg, done, cx| {
                    let mgr = mgr_btx.clone();
                    br_btx.spawn_to_gpui(
                        cx,
                        move |_| async move { mgr.begin_transaction(&cfg).await.map_err(|e| e.to_string()) },
                        move |res, cx| cx.update(|cx| done(res, cx)),
                    );
                })),
                commit_tx: Some(Arc::new(move |ds_id, done, cx| {
                    let mgr = mgr_ctx.clone();
                    br_ctx.spawn_to_gpui(
                        cx,
                        move |_| async move { mgr.commit(ds_id).await.map_err(|e| e.to_string()) },
                        move |res, cx| cx.update(|cx| done(res, cx)),
                    );
                })),
                rollback_tx: Some(Arc::new(move |ds_id, done, cx| {
                    let mgr = mgr_rtx.clone();
                    br_rtx.spawn_to_gpui(
                        cx,
                        move |_| async move { mgr.rollback(ds_id).await.map_err(|e| e.to_string()) },
                        move |res, cx| cx.update(|cx| done(res, cx)),
                    );
                })),
                disconnect_ds: Some(Arc::new(move |ds_id, done, cx| {
                    let mgr = mgr_disc.clone();
                    br_disc.spawn_to_gpui(
                        cx,
                        move |_| async move {
                            mgr.disconnect(ds_id).await;
                            Ok(())
                        },
                        move |res, cx| cx.update(|cx| done(res, cx)),
                    );
                })),
                reset_broken_ds: Arc::new(move |ds_id| {
                    mgr_reset.acknowledge_broken_session(ds_id);
                }),
                datasource_store: ds_store_for_hooks,
                catalog_store: cat_store_for_hooks.clone(),
                history_store: hist_store_for_hooks,
                ai_prompt: build_ai_prompt_hook(
                    cat_store_for_hooks.clone(),
                    store_for_win.clone(),
                    secrets_for_hooks.clone(),
                    #[cfg(feature = "ai")]
                    copilot_for_hooks.clone(),
                    bridge_for_hooks.clone(),
                ),
                inline_completion: build_inline_completion_hook(
                    cat_store_for_hooks,
                    store_for_win.clone(),
                    secrets_for_hooks.clone(),
                    #[cfg(feature = "ai")]
                    copilot_for_hooks.clone(),
                    bridge_for_hooks.clone(),
                ),
                copilot_auth: build_copilot_auth_callbacks(
                    #[cfg(feature = "ai")]
                    copilot_for_hooks.clone(),
                    bridge_for_hooks.clone(),
                ),
                save_ai_settings: {
                    let st = store_for_win.clone();
                    let sec = secrets_for_hooks.clone();
                    #[cfg(feature = "ai")]
                    let cop = copilot_for_hooks;
                    Arc::new(move |mut req| {
                        if let Some(key_upd) = req.api_key_update {
                            match key_upd {
                                Some(secret) => {
                                    sec.set_secret(AI_KEYCHAIN_SECRET_ID, &secret)
                                        .map_err(|e| e.to_string())?;
                                    req.config.has_saved_api_key = true;
                                }
                                None => {
                                    let _ = sec.delete_secret(AI_KEYCHAIN_SECRET_ID);
                                    req.config.has_saved_api_key = false;
                                }
                            }
                        }
                        if let Some(store) = &st {
                            store
                                .set_setting("ai_settings", &req.config)
                                .map_err(|e| e.to_string())?;
                        }
                        #[cfg(feature = "ai")]
                        cop.reconfigure(to_copilot_config(&req.config));
                        Ok(req.config)
                    })
                },
                has_ai_api_key: {
                    let sec = secrets_for_hooks.clone();
                    Arc::new(move || sec.get_secret(AI_KEYCHAIN_SECRET_ID).ok().flatten().is_some())
                },
            };

            let shell = cx.new(|cx| WorkspaceShell::new(store_for_win, hooks, None, window, cx));

            if !cli_files.is_empty() {
                let files = cli_files.clone();
                let weak_cli = shell.downgrade();
                window.on_next_frame(move |window, cx| {
                    let _ = weak_cli.update(cx, |s, cx| {
                        for p in &files {
                            s.open_cli_path(p, window, cx);
                        }
                    });
                });
            }

            let weak_shell = shell.downgrade();
            window.on_next_frame(move |_window, cx| {
                let first_frame_ms = boot_start.elapsed().as_secs_f64() * 1000.0;
                let rss_mb = memory::current_rss_mb().unwrap_or(0.0);
                tracing::info!(
                    first_frame_ms = format_args!("{first_frame_ms:.2}"),
                    rss_mb = format_args!("{rss_mb:.2}"),
                    "first frame rendered"
                );
                let _ = weak_shell.update(cx, |s, cx| {
                    s.record_startup_ms(first_frame_ms, cx);
                });

                if let Some(delay_ms) = smoke_exit_ms {
                    bridge_for_smoke.spawn_to_gpui(
                        cx,
                        move |_token| async move {
                            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        },
                        move |(), cx| {
                            let final_rss_mb = memory::current_rss_mb().unwrap_or(0.0);
                            tracing::info!(
                                first_frame_ms = format_args!("{first_frame_ms:.2}"),
                                idle_rss_mb = format_args!("{final_rss_mb:.2}"),
                                "smoke exit telemetry"
                            );
                            cx.update(|cx| cx.quit());
                        },
                    );
                }
            });

            cx.new(|cx| Root::new(shell, window, cx))
        })
        .detach();

        cx.activate(true);
    });

    Ok(())
}
