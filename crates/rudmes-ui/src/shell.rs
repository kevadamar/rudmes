//! Main dockable workspace shell wiring Explorer, Multi-tab SQL Consoles,
//! streaming Results, Services, History (FTS5), Files, Output, Connection Dialog,
//! Cmd+O, Quick Documentation, Safety Modals, and Graceful Shutdown (`Cmd+Q`).

use crate::actions::{
    AiInlinePrompt, AttachFolder, CancelQuery, ColumnsList, CommitChanges, DumpDatabase,
    ExecuteQuery, FormatSql, GotoDatabaseObject, ImportDataGrip, NewConnection, NewSqlConsole,
    OpenCommandPalette, OpenFile, OpenHistory, OpenNotebook, OpenSettings, QuickDoc, QuitApp,
    ReclaimMemory, RefreshCatalog, RollbackChanges, RunScript, SHORTCUT_AI_PROMPT,
    SHORTCUT_BOTTOM_DOCK, SHORTCUT_COMMAND_PALETTE, SHORTCUT_GOTO_OBJECT, SHORTCUT_LEFT_DOCK,
    SHORTCUT_NEW_CONNECTION, SHORTCUT_NEW_CONSOLE, SHORTCUT_RIGHT_DOCK, SHORTCUT_SETTINGS,
    SHORTCUT_TOGGLE_THEME, SHORTCUT_ZOOM_RESET, ScrollFromEditor, SelectInDatabaseView,
    ShowExplainPanel, ShowHistoryPanel, ShowOutputPanel, ShowProblemsPanel, ShowResultsPanel,
    ShowServicesPanel, ToggleBookmark, ToggleBottomDock, ToggleLeftDock, ToggleMemoryHud,
    ToggleRightDock, ToggleTheme, ToggleTxMode, TryDemoDb, ZoomIn, ZoomOut, ZoomReset,
    tooltip_with_shortcut,
};
use crate::ai_overlay::open_ai_prompt_dialog;
use crate::changes_panel::DatabaseChangesPanel;
use crate::connection_dialog::{
    ConnectionDialogCallbacks, ConnectionTestResult, SaveDataSourceRequest, open_connection_dialog,
};
use crate::data_grid::{DataGridCallbacks, DataGridPanel, GridSource};
use crate::dump_dialog::{CancelDumpCb, OpenSqlFileCb, StartDumpCb, open_dump_sql_dialog};
use crate::explorer::{ExplorerCallbacks, ExplorerPanel};
use crate::goto_object::open_goto_object_dialog;
use crate::grid_dialogs::open_local_file_dialog;
use crate::import_wizard::open_import_wizard;
use crate::notebook_panel::{NotebookCellOutput, SqlNotebookPanel};
use crate::palette::open_command_palette;
use crate::panels::{
    ExplainPanel, ExplainViewNode, FilesPanel, HistoryPanel, OutputEntry, OutputLevel, OutputPanel,
    ProblemsPanel, ServiceRow, ServicesCallbacks, ServicesPanel, SharedOutputLog, StatsPanel,
    StructurePanel, ValueEditorPanel, WelcomePanel,
};
use crate::param_dialog::open_param_dialog;
use crate::phase5_dialogs::open_modify_table_dialog;
use crate::quick_doc::open_quick_doc_dialog;
use crate::results_panel::{ExecutingQueryState, ResultTab, ResultsPanel};
use crate::safety_dialogs::{
    QuitChoice, open_destructive_confirm_dialog, open_quit_confirm_dialog,
};
use crate::schema_picker::{FetchSchemasCb, open_schema_picker_dialog};
use crate::settings_dialog::{
    AiSettingsConfig, AiSettingsSaveRequest, CopilotAuthCallbacks, SettingsTab,
    open_settings_dialog,
};
use crate::sql_console::{ConsoleCallbacks, InlineCompletionHook, SqlConsolePanel};
use crate::sql_dialogs::{open_completion_dialog, open_intentions_dialog, open_templates_dialog};
use crate::sync::identifier_at_offset;
use crate::theme::{
    ThemePreset, ZOOM_STEP, apply_rudmes_theme, apply_zoom_scale, brutal_ink, brutal_shadow,
    clamp_zoom, tabular_nums,
};
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement, Render, SharedString, Styled, Subscription, WeakEntity, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_component::TitleBar;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::dock::{
    DockArea, DockEvent, DockLayout, DockPlacement, DockSkin, PanelId, panel_handle,
};
use gpui_component::status_bar::StatusBar;
use gpui_component::theme::{ActiveTheme as _, ThemeMode};
use gpui_component::{Icon, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use parking_lot::RwLock;
use rudmes_core::{
    ColumnMeta, DataSourceConfig, DataSourceId, DialectId, ErrorLocation, SecretString, SqlValue,
    quote_ident,
};
use rudmes_grid::{ChunkedColumnStore, DEFAULT_MAX_ROW_CAP, DataQuerySpec, load_local_file};
use rudmes_io::{DumpProgress, SqlDumpOptions};
use rudmes_sql::{bind_parameters, extract_parameters, split_statements};
use rudmes_storage::{CatalogStore, DataSourceScope, DataSourceStore, HistoryStore, StateStore};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Result returned from an async catalog introspection refresh.
#[derive(Debug, Clone)]
pub struct RefreshResult {
    pub ds_id: DataSourceId,
    pub ds_name: String,
    pub ok: bool,
    pub message: String,
}

/// Result chunk (or final summary/error) streamed from executing one SQL statement.
#[derive(Debug, Clone)]
pub struct QueryRunOutcome {
    pub title: String,
    pub sql: String,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub affected_rows: Option<u64>,
    pub exec_ms: f64,
    pub fetch_ms: f64,
    pub error: Option<String>,
    pub error_location: Option<ErrorLocation>,
    pub timed_out: bool,
    pub cancelled: bool,
    pub is_append: bool,
    pub is_done: bool,
}

/// Snapshot rendered in the optional live Memory & Idle Telemetry status HUD.
#[derive(Debug, Clone, Copy, Default)]
pub struct TelemetrySnapshot {
    pub rss_mb: Option<f64>,
    pub active_connections: usize,
    pub startup_ms: Option<f64>,
    pub reduce_motion: bool,
}

pub type TestConnectionHook = Arc<
    dyn Fn(
            DataSourceConfig,
            Option<SecretString>,
            Option<SecretString>,
            Arc<RwLock<Option<ConnectionTestResult>>>,
            &mut Window,
            &mut App,
        ) + Send
        + Sync,
>;
pub type RefreshDataSourceHook =
    Arc<dyn Fn(DataSourceConfig, Box<dyn FnOnce(RefreshResult, &mut App) + 'static>, &mut App)>;
pub type IntrospectSchemaHook = Arc<
    dyn Fn(DataSourceConfig, String, Box<dyn FnOnce(RefreshResult, &mut App) + 'static>, &mut App),
>;
pub type DiscoverSchemasHook = Arc<
    dyn Fn(
        DataSourceConfig,
        Box<dyn FnOnce(Result<Vec<rudmes_storage::CachedSchema>, String>, &mut App) + 'static>,
        &mut App,
    ),
>;
pub type SeedDemoDbHook =
    Arc<dyn Fn(Box<dyn FnOnce(Result<DataSourceConfig, String>, &mut App) + 'static>, &mut App)>;
pub type ExecuteSqlHook = Arc<
    dyn Fn(
        DataSourceConfig,
        String,
        Vec<SqlValue>,
        Box<dyn FnMut(QueryRunOutcome, &mut App) + 'static>,
        &mut App,
    ),
>;
pub type SaveDataSourceHook =
    Arc<dyn Fn(SaveDataSourceRequest) -> Result<DataSourceConfig, String> + Send + Sync>;
pub type ParseUrlHook =
    Arc<dyn Fn(&str) -> Result<(DataSourceConfig, Option<SecretString>), String> + Send + Sync>;
pub type SessionActionHook =
    Arc<dyn Fn(DataSourceId, Box<dyn FnOnce(Result<(), String>, &mut App) + 'static>, &mut App)>;
pub type ForceStopHook =
    Arc<dyn Fn(DataSourceId, Box<dyn FnOnce(Result<bool, String>, &mut App) + 'static>, &mut App)>;
pub type DumpDatabaseHook = Arc<
    dyn Fn(
        DataSourceConfig,
        SqlDumpOptions,
        Box<dyn FnMut(DumpProgress, &mut App) + 'static>,
        &mut App,
    ),
>;
pub type CancelDumpHook = Arc<dyn Fn(DataSourceId, &mut App)>;
pub type TxHook = Arc<
    dyn Fn(DataSourceConfig, Box<dyn FnOnce(Result<(), String>, &mut App) + 'static>, &mut App),
>;
pub type FetchStoreHook = Arc<
    dyn Fn(
        DataSourceConfig,
        String,
        Box<dyn FnOnce(Result<Arc<ChunkedColumnStore>, String>, &mut App) + 'static>,
        &mut App,
    ),
>;
pub type ExplainSqlHook = Arc<
    dyn Fn(
        DataSourceConfig,
        String,
        bool,
        Box<dyn FnOnce(Result<ExplainViewNode, String>, &mut App) + 'static>,
        &mut App,
    ),
>;
pub type QuitWithTxHook = Arc<dyn Fn(QuitChoice, &mut App)>;
pub type AiPromptHook = Arc<
    dyn Fn(
            DataSourceId,
            String,
            String,
            Box<dyn FnOnce(Result<String, String>, &mut App)>,
            &mut App,
        ) + Send
        + Sync,
>;
pub type SaveAiSettingsHook =
    Arc<dyn Fn(AiSettingsSaveRequest) -> Result<AiSettingsConfig, String> + Send + Sync>;

/// Platform/app callbacks injected from `rudmes-app` so `rudmes-ui` stays `unsafe`-free.
pub struct ShellHooks {
    pub read_rss_mb: Arc<dyn Fn() -> Option<f64> + Send + Sync>,
    pub reclaim_memory: Arc<dyn Fn() + Send + Sync>,
    pub active_connections: Arc<dyn Fn() -> usize + Send + Sync>,
    pub is_ds_connected: Arc<dyn Fn(DataSourceId) -> bool + Send + Sync>,
    pub is_ds_introspecting: Arc<dyn Fn(DataSourceId) -> bool + Send + Sync>,
    pub list_services: Arc<dyn Fn() -> Vec<ServiceRow> + Send + Sync>,
    pub uncommitted_tx_count: Arc<dyn Fn() -> usize + Send + Sync>,
    pub request_quit: Arc<dyn Fn(&mut App) + Send + Sync>,
    pub quit_with_tx: Option<QuitWithTxHook>,
    pub parse_url: ParseUrlHook,
    pub save_datasource: SaveDataSourceHook,
    pub delete_datasource: Arc<dyn Fn(DataSourceId) -> Result<(), String> + Send + Sync>,
    pub test_connection: TestConnectionHook,
    pub refresh_datasource: Option<RefreshDataSourceHook>,
    pub introspect_schema: Option<IntrospectSchemaHook>,
    pub discover_schemas: Option<DiscoverSchemasHook>,
    pub seed_demo_db: Option<SeedDemoDbHook>,
    pub execute_sql: Option<ExecuteSqlHook>,
    pub fetch_store: Option<FetchStoreHook>,
    pub explain_sql: Option<ExplainSqlHook>,
    pub cancel_query: Option<SessionActionHook>,
    pub force_stop_query: Option<ForceStopHook>,
    pub dump_database: Option<DumpDatabaseHook>,
    pub cancel_dump: Option<CancelDumpHook>,
    pub begin_tx: Option<TxHook>,
    pub commit_tx: Option<SessionActionHook>,
    pub rollback_tx: Option<SessionActionHook>,
    pub disconnect_ds: Option<SessionActionHook>,
    pub reset_broken_ds: Arc<dyn Fn(DataSourceId) + Send + Sync>,
    pub datasource_store: Option<DataSourceStore>,
    pub catalog_store: Option<CatalogStore>,
    pub history_store: Option<HistoryStore>,
    pub ai_prompt: Option<AiPromptHook>,
    pub inline_completion: Option<InlineCompletionHook>,
    pub copilot_auth: CopilotAuthCallbacks,
    pub save_ai_settings: SaveAiSettingsHook,
    pub has_ai_api_key: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl std::fmt::Debug for ShellHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellHooks").finish_non_exhaustive()
    }
}

impl Default for ShellHooks {
    fn default() -> Self {
        Self {
            read_rss_mb: Arc::new(|| None),
            reclaim_memory: Arc::new(|| {}),
            active_connections: Arc::new(|| 0),
            is_ds_connected: Arc::new(|_| false),
            is_ds_introspecting: Arc::new(|_| false),
            list_services: Arc::new(Vec::new),
            uncommitted_tx_count: Arc::new(|| 0),
            request_quit: Arc::new(|cx| cx.quit()),
            quit_with_tx: None,
            parse_url: Arc::new(|_| Err("URL parser not configured".into())),
            save_datasource: Arc::new(|req| Ok(req.config)),
            delete_datasource: Arc::new(|_| Ok(())),
            test_connection: Arc::new(|_, _, _, out, _, _| {
                *out.write() = Some(ConnectionTestResult {
                    ok: false,
                    summary: "Driver manager not initialized".into(),
                    remediation: None,
                });
            }),
            refresh_datasource: None,
            introspect_schema: None,
            discover_schemas: None,
            seed_demo_db: None,
            execute_sql: None,
            fetch_store: None,
            explain_sql: None,
            cancel_query: None,
            force_stop_query: None,
            dump_database: None,
            cancel_dump: None,
            begin_tx: None,
            commit_tx: None,
            rollback_tx: None,
            disconnect_ds: None,
            reset_broken_ds: Arc::new(|_| {}),
            datasource_store: None,
            catalog_store: None,
            history_store: None,
            ai_prompt: None,
            inline_completion: None,
            copilot_auth: CopilotAuthCallbacks::default(),
            save_ai_settings: Arc::new(|req| Ok(req.config)),
            has_ai_api_key: Arc::new(|| false),
        }
    }
}

#[derive(Debug, Clone)]
struct ActiveRunInfo {
    ds_id: DataSourceId,
    ds_name: String,
    started_at: Instant,
    timeout_secs: u64,
    cancelling: bool,
    cancel_flag: Arc<AtomicBool>,
}

/// Root workspace view combining TitleBar, DockArea, and StatusBar.
pub struct WorkspaceShell {
    focus_handle: FocusHandle,
    dock_area: Entity<DockArea>,
    explorer: Entity<ExplorerPanel>,
    results: Entity<ResultsPanel>,
    services: Entity<ServicesPanel>,
    history: Entity<HistoryPanel>,
    files: Entity<FilesPanel>,
    value_editor: Entity<ValueEditorPanel>,
    stats: Entity<StatsPanel>,
    explain: Entity<ExplainPanel>,
    problems: Entity<ProblemsPanel>,
    changes: Entity<DatabaseChangesPanel>,
    structure: Entity<StructurePanel>,
    bottom_panels: HashMap<&'static str, PanelId>,
    active_console_id: Option<String>,
    consoles: Vec<(String, WeakEntity<SqlConsolePanel>)>,
    grids: Vec<(String, WeakEntity<DataGridPanel>)>,
    active_grid_id: Option<String>,
    active_runs: HashMap<String, ActiveRunInfo>,
    status_timer_task: Option<gpui::Task<()>>,
    next_console_num: usize,
    next_grid_num: usize,
    store: Option<StateStore>,
    hooks: Rc<ShellHooks>,
    output_log: SharedOutputLog,
    telemetry: TelemetrySnapshot,
    show_memory_hud: bool,
    zoom_scale: f32,
    ai_settings: Arc<RwLock<AiSettingsConfig>>,
    status_message: SharedString,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for WorkspaceShell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceShell")
            .field("telemetry", &self.telemetry)
            .field("consoles", &self.consoles.len())
            .field("status_message", &self.status_message)
            .finish_non_exhaustive()
    }
}

impl WorkspaceShell {
    /// Creates the dockable workspace shell and restores any crash-safe SQL drafts.
    pub fn new(
        store: Option<StateStore>,
        hooks: ShellHooks,
        startup_ms: Option<f64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let hooks = Rc::new(hooks);
        let output_log: SharedOutputLog = Arc::new(RwLock::new(vec![OutputEntry {
            level: OutputLevel::Info,
            timestamp: current_hms(),
            message: format!(
                "rudmes v{} ready{}",
                env!("CARGO_PKG_VERSION"),
                startup_ms
                    .map(|ms| format!(" ({ms:.1} ms)"))
                    .unwrap_or_default()
            ),
        }]));

        let (dock_area, skin) = DockSkin::dock_area("rudmes-main", Some(2), window, cx);
        skin.set_toggle_button_visible(true, cx);
        skin.set_close_button_visible(true, cx);

        let weak_shell = cx.weak_entity();
        let explorer_callbacks = ExplorerCallbacks {
            on_refresh_ds: Some(Rc::new({
                let weak = weak_shell.clone();
                move |cfg, _window, cx| {
                    let weak = weak.clone();
                    cx.defer(move |cx| {
                        let _ = weak.update(cx, |this, cx| this.trigger_refresh(cfg, cx));
                    });
                }
            })),
            on_select_schemas: Some(Rc::new({
                let weak = weak_shell.clone();
                move |cfg, window, cx| {
                    let weak = weak.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.open_schema_picker(cfg, window, cx);
                        });
                    });
                }
            })),
            on_dump_sql: Some(Rc::new({
                let weak = weak_shell.clone();
                move |cfg, schema_opt, tables, window, cx| {
                    let weak = weak.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.open_dump_dialog_for(cfg, schema_opt, tables, window, cx);
                        });
                    });
                }
            })),
            on_edit_ds: Some(Rc::new({
                let weak = weak_shell.clone();
                move |scope, cfg, window, cx| {
                    let weak = weak.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.open_ds_dialog(Some((scope, cfg)), window, cx);
                        });
                    });
                }
            })),
            on_delete_ds: Some(Rc::new({
                let weak = weak_shell.clone();
                move |ds_id, _window, cx| {
                    let weak = weak.clone();
                    cx.defer(move |cx| {
                        let _ = weak.update(cx, |this, cx| this.delete_ds(ds_id, cx));
                    });
                }
            })),
            on_disconnect_ds: Some(Rc::new({
                let weak = weak_shell.clone();
                move |ds_id, _window, cx| {
                    let weak = weak.clone();
                    cx.defer(move |cx| {
                        let _ = weak.update(cx, |this, cx| this.disconnect_ds(ds_id, cx));
                    });
                }
            })),
            on_new_console: Some(Rc::new({
                let weak = weak_shell.clone();
                move |cfg, schema_opt, window, cx| {
                    let weak = weak.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.open_console_for_ds(cfg, schema_opt, window, cx);
                        });
                    });
                }
            })),
            on_forget_schema: Some(Rc::new({
                let weak = weak_shell.clone();
                move |ds_id, schema, _window, cx| {
                    let weak = weak.clone();
                    cx.defer(move |cx| {
                        let _ = weak.update(cx, |this, cx| {
                            if let Some(cat) = this.hooks.catalog_store.clone() {
                                let _ = cat.forget_schema(ds_id, &schema);
                            }
                            this.explorer.update(cx, |e, cx| {
                                e.rebuild_rows();
                                cx.notify();
                            });
                            this.set_notice(format!("Forgot cached schema '{schema}'"), cx);
                        });
                    });
                }
            })),
            on_quick_doc: Some(Rc::new({
                let weak = weak_shell.clone();
                move |oid, window, cx| {
                    let weak = weak.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| this.show_quick_doc(oid, window, cx));
                    });
                }
            })),
            on_jump_to_data: Some(Rc::new({
                let weak = weak_shell.clone();
                move |oid, window, cx| {
                    let weak = weak.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| this.open_table_grid(oid, window, cx));
                    });
                }
            })),
            on_generate_select: Some(Rc::new({
                let weak = weak_shell.clone();
                move |oid, window, cx| {
                    let weak = weak.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.generate_select_for_object(oid, window, cx);
                        });
                    });
                }
            })),
            on_modify_table: Some(Rc::new({
                let weak = weak_shell.clone();
                move |oid, window, cx| {
                    let weak = weak.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.open_modify_table_for_object(oid, window, cx);
                        });
                    });
                }
            })),
            on_select_object: None,
            is_connected: Some(hooks.is_ds_connected.clone()),
            is_introspecting: Some(hooks.is_ds_introspecting.clone()),
            on_expand_schema: Some(Rc::new({
                let weak = weak_shell.clone();
                move |cfg, schema_name, cx| {
                    let weak = weak.clone();
                    cx.defer(move |cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.trigger_lazy_schema_introspect(cfg, schema_name, cx);
                        });
                    });
                }
            })),
        };

        let services_callbacks = ServicesCallbacks {
            on_commit: Some(Rc::new({
                let weak = weak_shell.clone();
                move |ds_id, cx| {
                    let weak = weak.clone();
                    cx.defer(move |cx| {
                        let _ = weak.update(cx, |this, cx| this.commit_ds(ds_id, cx));
                    });
                }
            })),
            on_rollback: Some(Rc::new({
                let weak = weak_shell.clone();
                move |ds_id, cx| {
                    let weak = weak.clone();
                    cx.defer(move |cx| {
                        let _ = weak.update(cx, |this, cx| this.rollback_ds(ds_id, cx));
                    });
                }
            })),
            on_disconnect: Some(Rc::new({
                let weak = weak_shell.clone();
                move |ds_id, cx| {
                    let weak = weak.clone();
                    cx.defer(move |cx| {
                        let _ = weak.update(cx, |this, cx| this.disconnect_ds(ds_id, cx));
                    });
                }
            })),
            on_reset_broken: Some(Rc::new({
                let weak = weak_shell.clone();
                move |ds_id, cx| {
                    let weak = weak.clone();
                    cx.defer(move |cx| {
                        let _ = weak.update(cx, |this, cx| {
                            (this.hooks.reset_broken_ds)(ds_id);
                            this.refresh_services(cx);
                            this.set_notice("Reset broken session — ready to reconnect", cx);
                        });
                    });
                }
            })),
        };

        let explorer = cx.new(|cx| {
            ExplorerPanel::new(hooks.catalog_store.clone(), explorer_callbacks, window, cx)
        });
        let files = cx.new(|cx| {
            let weak = weak_shell.clone();
            FilesPanel::new(
                hooks.history_store.clone(),
                Some(Rc::new(move |path, window, cx| {
                    let weak = weak.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| this.open_sql_file(&path, window, cx));
                    });
                })),
                window,
                cx,
            )
        });
        let welcome = cx.new(WelcomePanel::new);
        let results = cx.new(|cx| {
            let weak_jump = weak_shell.clone();
            let weak_ref = weak_shell.clone();
            let weak_stop = weak_shell.clone();
            let weak_fstop = weak_shell.clone();
            let weak_retry = weak_shell.clone();
            let mut panel = ResultsPanel::new(
                Some(Rc::new(move |src_tab, line, col, msg, window, cx| {
                    let weak = weak_jump.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            if let Some(tid) = src_tab
                                && let Some(con) = this.find_console(&tid)
                            {
                                con.update(cx, |c, cx| {
                                    c.jump_to_error(line, col, Some(msg), window, cx)
                                });
                            }
                        });
                    });
                })),
                Some(Rc::new(move |tab_id, sql, ds_opt, params, _window, cx| {
                    let weak = weak_ref.clone();
                    cx.defer(move |cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.refresh_result_tab(tab_id, sql, ds_opt, params, cx);
                        });
                    });
                })),
                cx,
            );
            panel.set_execution_callbacks(
                Some(Rc::new(move |ds_id, cx| {
                    let weak = weak_stop.clone();
                    cx.defer(move |cx| {
                        let _ = weak.update(cx, |this, cx| this.cancel_ds_query(ds_id, cx));
                    });
                })),
                Some(Rc::new(move |ds_id, cx| {
                    let weak = weak_fstop.clone();
                    cx.defer(move |cx| {
                        let _ = weak.update(cx, |this, cx| this.force_stop_ds_query(ds_id, cx));
                    });
                })),
                Some(Rc::new(
                    move |tab_id, sql, ds_opt, params, next_timeout, _window, cx| {
                        let weak = weak_retry.clone();
                        cx.defer(move |cx| {
                            let _ = weak.update(cx, |this, cx| {
                                let mut ds_mut = ds_opt;
                                if let Some(d) = ds_mut.as_mut() {
                                    d.query_timeout_secs = Some(next_timeout);
                                }
                                this.refresh_result_tab(tab_id, sql, ds_mut, params, cx);
                            });
                        });
                    },
                )),
            );
            panel
        });
        let services = cx.new(|cx| ServicesPanel::new(services_callbacks, cx));
        let output = cx.new(|cx| OutputPanel::new(output_log.clone(), cx));
        let history = cx.new(|cx| {
            let weak = weak_shell.clone();
            HistoryPanel::new(
                hooks.history_store.clone(),
                Some(Rc::new(move |sql, window, cx| {
                    let weak = weak.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.paste_sql_into_console(sql, window, cx);
                        });
                    });
                })),
                window,
                cx,
            )
        });
        let explain = cx.new(ExplainPanel::new);
        let jump_to_active_console: crate::panels::JumpProblemCb = {
            let weak = weak_shell.clone();
            Rc::new(move |line, col, window, cx| {
                let weak = weak.clone();
                window.defer(cx, move |window, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if let Some(con) = this.active_or_last_console() {
                            con.update(cx, |c, cx| c.jump_to_error(line, col, None, window, cx));
                        }
                    });
                });
            })
        };
        let problems = cx.new(|cx| ProblemsPanel::new(Some(jump_to_active_console.clone()), cx));
        let value_editor = cx.new(|cx| {
            let weak = weak_shell.clone();
            ValueEditorPanel::new(
                Some(Rc::new(move |row, col, val, cx| {
                    let weak = weak.clone();
                    cx.defer(move |cx| {
                        let _ = weak.update(cx, |this, cx| {
                            if let Some(gid) = this.active_grid_id.clone()
                                && let Some(grid) = this.find_grid(&gid)
                            {
                                grid.update(cx, |g, cx| {
                                    g.apply_value_editor_edit(row, col, val, cx)
                                });
                            }
                        });
                    });
                })),
                window,
                cx,
            )
        });
        let structure = cx.new(|cx| StructurePanel::new(Some(jump_to_active_console), cx));
        let stats = cx.new(StatsPanel::new);
        let changes = cx.new(|cx| {
            let weak = weak_shell.clone();
            DatabaseChangesPanel::new(
                Some(Rc::new(move |stmts, _, cx| {
                    let weak = weak.clone();
                    cx.defer(move |cx| {
                        let _ = weak.update(cx, |this, cx| {
                            let Some(ds) = this.default_datasource() else {
                                this.set_notice(
                                    "Select a Data Source before submitting DDL batch",
                                    cx,
                                );
                                return;
                            };
                            if let Some(exec) = this.hooks.execute_sql.clone() {
                                let count = stmts.len();
                                for sql in stmts {
                                    exec(ds.clone(), sql, Vec::new(), Box::new(|_, _| {}), cx);
                                }
                                this.set_notice(
                                    format!("Submitted {count} staged DDL statement(s)"),
                                    cx,
                                );
                            }
                        });
                    });
                })),
                cx,
            )
        });

        let results_h = panel_handle(results.clone());
        let services_h = panel_handle(services.clone());
        let output_h = panel_handle(output);
        let history_h = panel_handle(history.clone());
        let explain_h = panel_handle(explain.clone());
        let problems_h = panel_handle(problems.clone());
        let changes_h = panel_handle(changes.clone());

        let mut bottom_panels = HashMap::new();
        bottom_panels.insert("Results", results_h.panel_id(cx));
        bottom_panels.insert("Services", services_h.panel_id(cx));
        bottom_panels.insert("Output", output_h.panel_id(cx));
        bottom_panels.insert("History", history_h.panel_id(cx));
        bottom_panels.insert("Explain", explain_h.panel_id(cx));
        bottom_panels.insert("Problems", problems_h.panel_id(cx));
        bottom_panels.insert("Changes", changes_h.panel_id(cx));

        dock_area.update(cx, |area, cx| {
            area.set_bottom_dock_spans_sides(false, cx);
            area.set_center(
                DockLayout::tabs().panel_view(panel_handle(welcome), cx),
                window,
                cx,
            );
            area.set_dock(
                DockPlacement::Left,
                DockLayout::tabs()
                    .panel_view(panel_handle(explorer.clone()), cx)
                    .panel_view(panel_handle(files.clone()), cx),
                window,
                cx,
            );
            area.set_dock_size(DockPlacement::Left, px(270.0), window, cx);
            area.set_dock(
                DockPlacement::Bottom,
                DockLayout::tabs()
                    .panel_view(results_h, cx)
                    .panel_view(services_h, cx)
                    .panel_view(output_h, cx)
                    .panel_view(history_h, cx)
                    .panel_view(explain_h, cx)
                    .panel_view(problems_h, cx)
                    .panel_view(changes_h, cx)
                    .active_index(0),
                window,
                cx,
            );
            area.set_dock_size(DockPlacement::Bottom, px(220.0), window, cx);
            area.set_dock(
                DockPlacement::Right,
                DockLayout::tabs()
                    .panel_view(panel_handle(value_editor.clone()), cx)
                    .panel_view(panel_handle(structure.clone()), cx)
                    .panel_view(panel_handle(stats.clone()), cx),
                window,
                cx,
            );
            area.set_dock_size(DockPlacement::Right, px(250.0), window, cx);
            area.toggle_dock(DockPlacement::Right, window, cx);
        });

        let show_memory_hud = store
            .as_ref()
            .and_then(|s| s.get_setting::<bool>("show_memory_hud").ok().flatten())
            .unwrap_or(true);
        let saved_zoom = store
            .as_ref()
            .and_then(|s| s.get_setting::<f32>("ui_zoom_scale").ok().flatten())
            .map(clamp_zoom)
            .unwrap_or(1.0);
        let zoom_scale = apply_zoom_scale(saved_zoom, window, cx);
        let ai_settings = Arc::new(RwLock::new(
            store
                .as_ref()
                .and_then(|s| {
                    s.get_setting::<AiSettingsConfig>("ai_settings")
                        .ok()
                        .flatten()
                })
                .unwrap_or_default(),
        ));

        let telemetry = TelemetrySnapshot {
            rss_mb: (hooks.read_rss_mb)(),
            active_connections: (hooks.active_connections)(),
            startup_ms,
            reduce_motion: cx.reduce_motion(),
        };

        let mut subscriptions = Vec::new();
        let store_for_layout = store.clone();
        subscriptions.push(cx.subscribe(
            &dock_area,
            move |this: &mut Self, area, event: &DockEvent, cx| {
                if matches!(event, DockEvent::LayoutChanged)
                    && let Some(store) = &store_for_layout
                {
                    let dumped = area.read(cx).dump(cx);
                    if let Ok(json) = serde_json::to_string(&dumped)
                        && let Err(err) = store.save_layout_json(&json)
                    {
                        this.push_log(OutputLevel::Warn, format!("Layout save failed: {err}"));
                    }
                }
            },
        ));
        subscriptions.push(window.observe_window_appearance(|window, cx| {
            let mode = ThemeMode::from(window.appearance());
            apply_rudmes_theme(mode, Some(window), cx);
        }));

        let weak_first = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            let _ = weak_first.update(cx, |this, cx| {
                this.telemetry.rss_mb = (this.hooks.read_rss_mb)();
                this.telemetry.reduce_motion = cx.reduce_motion();
                this.reload_datasources(cx);
                this.restore_drafts(window, cx);
                cx.notify();
            });
        });

        Self {
            focus_handle: cx.focus_handle(),
            dock_area,
            explorer,
            results,
            services,
            history,
            files,
            value_editor,
            stats,
            explain,
            problems,
            changes,
            structure,
            bottom_panels,
            active_console_id: None,
            consoles: Vec::new(),
            grids: Vec::new(),
            active_grid_id: None,
            active_runs: HashMap::new(),
            status_timer_task: None,
            next_console_num: 1,
            next_grid_num: 1,
            store,
            hooks,
            output_log,
            telemetry,
            show_memory_hud,
            zoom_scale,
            ai_settings,
            status_message: SharedString::from("Ready"),
            _subscriptions: subscriptions,
        }
    }

    /// Queues a local DDL/routine change into the bottom-dock `Changes` staging panel (`P5-15`).
    pub fn stage_ddl_change(
        &mut self,
        object_name: impl Into<String>,
        kind: crate::changes_panel::ChangeKind,
        sql: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.changes
            .update(cx, |p, cx| p.stage_change(object_name, kind, sql, cx));
    }

    pub fn record_startup_ms(&mut self, startup_ms: f64, cx: &mut Context<Self>) {
        self.telemetry.startup_ms = Some(startup_ms);
        self.telemetry.rss_mb = (self.hooks.read_rss_mb)();
        self.push_log(
            OutputLevel::Info,
            format!("First frame ready in {startup_ms:.1} ms"),
        );
        cx.notify();
    }

    fn find_console(&mut self, tab_id: &str) -> Option<Entity<SqlConsolePanel>> {
        self.consoles.retain(|(_, w)| w.upgrade().is_some());
        self.consoles
            .iter()
            .find(|(id, _)| id == tab_id)
            .and_then(|(_, w)| w.upgrade())
    }

    fn active_or_last_console(&mut self) -> Option<Entity<SqlConsolePanel>> {
        self.consoles.retain(|(_, w)| w.upgrade().is_some());
        self.active_console_id
            .as_deref()
            .and_then(|aid| self.consoles.iter().find(|(id, _)| id == aid))
            .or_else(|| self.consoles.last())
            .and_then(|(_, w)| w.upgrade())
    }

    fn find_grid(&mut self, grid_id: &str) -> Option<Entity<DataGridPanel>> {
        self.grids.retain(|(_, w)| w.upgrade().is_some());
        self.grids
            .iter()
            .find(|(id, _)| id == grid_id)
            .and_then(|(_, w)| w.upgrade())
    }

    fn console_callbacks(&self, cx: &mut Context<Self>) -> ConsoleCallbacks {
        let weak = cx.weak_entity();
        // Every child-to-parent callback defers via `window.defer` / `cx.defer` so the
        // emitting `SqlConsolePanel` releases its GPUI entity borrow before `WorkspaceShell`
        // reads or updates it (preventing re-entrant `EntityMap` panics).
        ConsoleCallbacks {
            on_run_sql: Some(Rc::new({
                let w = weak.clone();
                move |tab_id, sql, ds, is_script, window, cx| {
                    let w = w.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = w.update(cx, |this, cx| {
                            this.run_sql_from_console(tab_id, sql, ds, is_script, window, cx);
                        });
                    });
                }
            })),
            on_cancel: Some(Rc::new({
                let w = weak.clone();
                move |ds_id, cx| {
                    let w = w.clone();
                    cx.defer(move |cx| {
                        let _ = w.update(cx, |this, cx| this.cancel_ds_query(ds_id, cx));
                    });
                }
            })),
            on_force_cancel: Some(Rc::new({
                let w = weak.clone();
                move |ds_id, cx| {
                    let w = w.clone();
                    cx.defer(move |cx| {
                        let _ = w.update(cx, |this, cx| this.force_stop_ds_query(ds_id, cx));
                    });
                }
            })),
            on_begin_tx: Some(Rc::new({
                let w = weak.clone();
                move |ds, cx| {
                    let w = w.clone();
                    cx.defer(move |cx| {
                        let _ = w.update(cx, |this, cx| this.begin_tx_ds(ds, cx));
                    });
                }
            })),
            on_commit: Some(Rc::new({
                let w = weak.clone();
                move |ds, cx| {
                    let w = w.clone();
                    cx.defer(move |cx| {
                        let _ = w.update(cx, |this, cx| this.commit_ds(ds.id, cx));
                    });
                }
            })),
            on_rollback: Some(Rc::new({
                let w = weak.clone();
                move |ds, cx| {
                    let w = w.clone();
                    cx.defer(move |cx| {
                        let _ = w.update(cx, |this, cx| this.rollback_ds(ds.id, cx));
                    });
                }
            })),
            on_bookmark: Some(Rc::new({
                let w = weak.clone();
                move |title, ds_id, line, cx| {
                    let w = w.clone();
                    cx.defer(move |cx| {
                        let _ = w.update(cx, |this, cx| {
                            if let Some(st) = &this.hooks.history_store {
                                let ds_s = ds_id.map(|id| id.to_string());
                                let _ = st.add_bookmark(
                                    &format!("{title}:{line}"),
                                    "sql_line",
                                    ds_s.as_deref(),
                                    &title,
                                    Some(line),
                                );
                            }
                            this.set_notice(format!("Bookmarked {title} line {line}"), cx);
                        });
                    });
                }
            })),
            on_cycle_ds: None,
            on_list_ds: None,
            on_explain: Some(Rc::new({
                let w = weak.clone();
                move |sql, ds_opt, analyze, window, cx| {
                    let w = w.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = w.update(cx, |this, cx| {
                            this.run_explain(sql, ds_opt, analyze, window, cx);
                        });
                    });
                }
            })),
            on_analyze: Some(Rc::new({
                let w = weak.clone();
                let cat = self.hooks.catalog_store.clone();
                move |tab_id, sql, ds_opt, cx| {
                    let w = w.clone();
                    let cat = cat.clone();
                    let dialect = ds_opt.as_ref().map_or(DialectId::GenericSql, |d| d.dialect);
                    let ro = ds_opt.as_ref().is_some_and(|d| d.read_only);
                    let ds_id = ds_opt.as_ref().map(|d| d.id);
                    // Offload SQL AST inspection & SQLite catalog resolution off the UI main thread.
                    cx.spawn(async move |cx| {
                        let (diags, outline) = cx
                            .background_executor()
                            .spawn(async move {
                                let diags =
                                    rudmes_sql::inspect_sql(&sql, dialect, cat.as_ref(), ds_id, ro);
                                let outline = rudmes_sql::extract_outline(&sql, dialect);
                                (diags, outline)
                            })
                            .await;
                        cx.update(|cx| {
                            let _ = w.update(cx, |this, cx| {
                                this.active_console_id = Some(tab_id);
                                this.problems
                                    .update(cx, |p, cx| p.set_diagnostics(diags, cx));
                                this.structure
                                    .update(cx, |s, cx| s.set_outline(outline, cx));
                            });
                        });
                    })
                    .detach();
                }
            })),
            on_complete: Some(Rc::new({
                let w = weak.clone();
                move |tab_id, sql, cursor, ds_opt, window, cx| {
                    let w = w.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = w.update(cx, |this, cx| {
                            let dialect =
                                ds_opt.as_ref().map_or(DialectId::GenericSql, |d| d.dialect);
                            let ds_id = ds_opt.as_ref().map(|d| d.id);
                            let items = rudmes_sql::complete_sql(
                                &sql,
                                cursor,
                                dialect,
                                this.hooks.catalog_store.as_ref(),
                                ds_id,
                            );
                            let w_ins = cx.weak_entity();
                            open_completion_dialog(
                                items,
                                Rc::new(move |txt, window, cx| {
                                    let w_ins = w_ins.clone();
                                    let tab_id = tab_id.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = w_ins.update(cx, |this, cx| {
                                            if let Some(con) = this.find_console(&tab_id) {
                                                con.update(cx, |c, cx| {
                                                    c.append_snippet(txt, window, cx)
                                                });
                                            }
                                        });
                                    });
                                }),
                                window,
                                cx,
                            );
                        });
                    });
                }
            })),
            on_intentions: Some(Rc::new({
                let w = weak.clone();
                move |tab_id, sql, _cursor, ds_opt, window, cx| {
                    let w = w.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = w.update(cx, |this, cx| {
                            let mut options = Vec::new();
                            if let Some(prev) = rudmes_sql::preview_dml_as_select(&sql) {
                                options.push(("Preview DML as SELECT".to_string(), prev));
                            }
                            if let (Some(cat), Some(ds)) = (&this.hooks.catalog_store, &ds_opt)
                                && let Some(expanded) =
                                    rudmes_sql::expand_column_list(&sql, cat, ds.id)
                            {
                                options.push(("Expand SELECT * column list".to_string(), expanded));
                            }
                            if let Some(gb) = rudmes_sql::replace_distinct_with_group_by(&sql) {
                                options.push(("Replace DISTINCT with GROUP BY".to_string(), gb));
                            }
                            if let Some(in_expr) = rudmes_sql::convert_equality_to_in(&sql) {
                                options.push((
                                    "Convert OR equalities to IN (...)".to_string(),
                                    in_expr,
                                ));
                            }
                            if let Some(eq_expr) = rudmes_sql::convert_in_to_equality(&sql) {
                                options.push((
                                    "Convert IN (...) to OR equalities".to_string(),
                                    eq_expr,
                                ));
                            }
                            if let Some(cmp) = rudmes_sql::convert_between_to_comparison(&sql) {
                                options.push(("Convert BETWEEN to >= AND <=".to_string(), cmp));
                            }
                            options.push((
                                "Extract statement into CTE (WITH)".to_string(),
                                rudmes_sql::extract_cte(&sql, "cte_result"),
                            ));
                            let w_ap = cx.weak_entity();
                            open_intentions_dialog(
                                options,
                                Rc::new(move |new_sql, window, cx| {
                                    let w_ap = w_ap.clone();
                                    let tab_id = tab_id.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = w_ap.update(cx, |this, cx| {
                                            if let Some(con) = this.find_console(&tab_id) {
                                                con.update(cx, |c, cx| {
                                                    c.set_sql_text(new_sql, window, cx)
                                                });
                                            }
                                        });
                                    });
                                }),
                                window,
                                cx,
                            );
                        });
                    });
                }
            })),
            on_templates: Some(Rc::new({
                let w = weak.clone();
                move |tab_id, _sql, _cursor, _ds_opt, window, cx| {
                    let w_ins = w.clone();
                    window.defer(cx, move |window, cx| {
                        open_templates_dialog(
                            rudmes_sql::builtin_templates(),
                            Rc::new(move |body, window, cx| {
                                let w_ins = w_ins.clone();
                                let tab_id = tab_id.clone();
                                window.defer(cx, move |window, cx| {
                                    let _ = w_ins.update(cx, |this, cx| {
                                        if let Some(con) = this.find_console(&tab_id) {
                                            con.update(cx, |c, cx| {
                                                c.set_sql_text(body, window, cx)
                                            });
                                        }
                                    });
                                });
                            }),
                            window,
                            cx,
                        );
                    });
                }
            })),
            on_ghost_request: Some(Rc::new({
                let w = weak;
                move |tab_id, sql, _cursor, ds_opt, cx| {
                    let w = w.clone();
                    cx.defer(move |cx| {
                        let _ = w.update(cx, |this, cx| {
                            let cfg = this.ai_settings.read().clone();
                            if !cfg.enabled || !cfg.inline_ghost_text {
                                return;
                            }
                            let Some(hook) = this.hooks.ai_prompt.clone() else {
                                return;
                            };
                            if sql.trim().len() < 4 {
                                return;
                            }
                            let ds_id = ds_opt.as_ref().map(|d| d.id).unwrap_or_default();
                            let w_done = cx.weak_entity();
                            hook(
                                ds_id,
                                "Generate".to_string(),
                                format!("Complete the next SQL clause:\n{sql}"),
                                Box::new(move |res, cx| {
                                    if let Ok(suggestion) = res {
                                        let _ = w_done.update(cx, |this, cx| {
                                            if let Some(con) = this.find_console(&tab_id) {
                                                con.update(cx, |c, cx| {
                                                    c.set_ghost_suggestion(suggestion, "AI", cx);
                                                });
                                            }
                                        });
                                    }
                                }),
                                cx,
                            );
                        });
                    });
                }
            })),
        }
    }

    fn build_console_callbacks(&self, cx: &mut Context<Self>) -> ConsoleCallbacks {
        let mut cbs = self.console_callbacks(cx);
        let ds_store = self.hooks.datasource_store.clone();
        let ds_store_list = ds_store.clone();
        cbs.on_cycle_ds = Some(Rc::new(move |cur_id| {
            let list = ds_store
                .as_ref()
                .and_then(|s| s.load_all().ok())
                .unwrap_or_default();
            if list.is_empty() {
                return None;
            }
            let idx = cur_id
                .and_then(|id| list.iter().position(|(_, c)| c.id == id))
                .map_or(0, |i| (i + 1) % list.len());
            list.get(idx).map(|(_, c)| c.clone())
        }));
        cbs.on_list_ds = Some(Rc::new(move || {
            ds_store_list
                .as_ref()
                .and_then(|s| s.load_all().ok())
                .unwrap_or_default()
                .into_iter()
                .map(|(_, c)| c)
                .collect()
        }));
        cbs
    }

    fn default_datasource(&self) -> Option<DataSourceConfig> {
        self.hooks
            .datasource_store
            .as_ref()
            .and_then(|s| s.load_all().ok())
            .and_then(|v| v.into_iter().next().map(|(_, c)| c))
    }

    fn restore_drafts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = &self.store else {
            return;
        };
        let drafts = store.load_drafts().unwrap_or_default();
        if drafts.is_empty() {
            return;
        }
        let all_ds = self
            .hooks
            .datasource_store
            .as_ref()
            .and_then(|s| s.load_all().ok())
            .unwrap_or_default();
        let count = drafts.len();
        for draft in drafts.into_iter().take(5) {
            let bound = draft
                .data_source_id
                .as_deref()
                .and_then(|id| all_ds.iter().find(|(_, c)| c.id.to_string() == id))
                .map(|(_, c)| c.clone());
            self.open_console_tab(
                Some(draft.tab_id),
                draft.title,
                draft.content,
                bound,
                None,
                window,
                cx,
            );
        }
        self.push_log(
            OutputLevel::Info,
            format!("Restored {count} draft SQL console(s) from WAL"),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn open_console_tab(
        &mut self,
        tab_id: Option<String>,
        title: String,
        initial_sql: String,
        ds: Option<DataSourceConfig>,
        file_path: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<SqlConsolePanel> {
        let id = tab_id.unwrap_or_else(|| {
            let n = self.next_console_num;
            self.next_console_num += 1;
            format!("console-{n}")
        });
        let cbs = self.build_console_callbacks(cx);
        let store = self.store.clone();
        let catalog = self.hooks.catalog_store.clone();
        let ai_settings = self.ai_settings.clone();
        let inline_completion = self.hooks.inline_completion.clone();
        let id_clone = id.clone();
        let panel = cx.new(|cx| {
            SqlConsolePanel::new(
                id_clone,
                title,
                initial_sql,
                ds,
                file_path,
                store,
                catalog,
                ai_settings,
                inline_completion,
                cbs,
                window,
                cx,
            )
        });
        self.consoles.push((id.clone(), panel.downgrade()));
        self.active_console_id = Some(id);
        self.dock_area.update(cx, |area, cx| {
            area.add_panel_view(
                panel_handle(panel.clone()),
                DockPlacement::Center,
                None,
                window,
                cx,
            );
        });
        panel
    }

    fn open_console_for_ds(
        &mut self,
        ds: DataSourceConfig,
        schema: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let n = self.next_console_num;
        let (title, initial_sql) = match schema {
            Some(sc) => {
                let stmt = match ds.dialect {
                    DialectId::MySql | DialectId::MariaDb | DialectId::TiDb => {
                        format!("USE {};\n\n", quote_ident(ds.dialect, &sc))
                    }
                    DialectId::PostgreSql | DialectId::CockroachDb | DialectId::Redshift => {
                        format!("SET search_path TO {};\n\n", quote_ident(ds.dialect, &sc))
                    }
                    _ => format!("-- Schema: {sc}\n"),
                };
                (format!("{sc}_{n}.sql"), stmt)
            }
            None => (
                format!("console_{n}.sql"),
                "-- Write SQL and press ⌘↩ to run\n".to_string(),
            ),
        };
        let ds_name = ds.name.clone();
        let _ = self.open_console_tab(None, title, initial_sql, Some(ds), None, window, cx);
        self.set_notice(format!("Opened SQL console for '{ds_name}'"), cx);
    }

    fn generate_select_for_object(
        &mut self,
        object_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(cat), Some(ds_store)) = (
            self.hooks.catalog_store.clone(),
            self.hooks.datasource_store.clone(),
        ) else {
            self.set_notice("Catalog store unavailable", cx);
            return;
        };
        let Ok(Some(detail)) = cat.get_table_detail(object_id) else {
            self.set_notice("Object not found in local catalog cache", cx);
            return;
        };
        let Some((_, ds)) = ds_store.load_all().ok().and_then(|all| {
            all.into_iter()
                .find(|(_, c)| c.id == detail.object.data_source_id)
        }) else {
            self.set_notice("Parent data source not found", cx);
            return;
        };
        let qualified = format!(
            "{}.{}",
            quote_ident(ds.dialect, &detail.object.schema_name),
            quote_ident(ds.dialect, &detail.object.name)
        );
        let sql = format!("SELECT *\nFROM {qualified}\nLIMIT 100;\n");
        let title = format!("{}.sql", detail.object.name);
        let _ = self.open_console_tab(None, title, sql, Some(ds), None, window, cx);
        self.set_notice(format!("Generated SELECT for {}", detail.object.name), cx);
    }

    fn open_modify_table_for_object(
        &mut self,
        object_id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(cat), Some(ds_store)) = (
            self.hooks.catalog_store.clone(),
            self.hooks.datasource_store.clone(),
        ) else {
            self.set_notice("Catalog store unavailable", cx);
            return;
        };
        let Ok(Some(detail)) = cat.get_table_detail(object_id) else {
            self.set_notice("Table metadata not found in catalog cache", cx);
            return;
        };
        let Some((_, ds)) = ds_store.load_all().ok().and_then(|all| {
            all.into_iter()
                .find(|(_, c)| c.id == detail.object.data_source_id)
        }) else {
            self.set_notice("Parent data source not found", cx);
            return;
        };
        let weak_exec = cx.weak_entity();
        let weak_con = cx.weak_entity();
        let ds_exec = ds.clone();
        let ds_con = ds.clone();
        let table_name = detail.object.name.clone();
        open_modify_table_dialog(
            ds.dialect,
            Some(detail.object.schema_name),
            detail.object.name,
            detail.columns,
            Rc::new(move |sql, _w, cx| {
                let weak_exec = weak_exec.clone();
                let ds_exec = ds_exec.clone();
                cx.defer(move |cx| {
                    let _ = weak_exec.update(cx, |this, cx| {
                        if let Some(exec) = this.hooks.execute_sql.clone() {
                            exec(ds_exec, sql, Vec::new(), Box::new(|_, _| {}), cx);
                            this.set_notice("Submitted Modify Table DDL", cx);
                        }
                    });
                });
            }),
            Rc::new(move |sql, window, cx| {
                let weak_con = weak_con.clone();
                let ds_con = ds_con.clone();
                let table_name = table_name.clone();
                window.defer(cx, move |window, cx| {
                    let _ = weak_con.update(cx, |this, cx| {
                        let _ = this.open_console_tab(
                            None,
                            format!("alter_{table_name}.sql"),
                            sql,
                            Some(ds_con),
                            None,
                            window,
                            cx,
                        );
                    });
                });
            }),
            window,
            cx,
        );
    }

    fn open_sql_file(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        match std::fs::read_to_string(path) {
            Ok(content) => {
                let title = std::path::Path::new(path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("script.sql")
                    .to_string();
                let ds = self.default_datasource();
                let _ = self.open_console_tab(
                    None,
                    title.clone(),
                    content,
                    ds,
                    Some(path.to_string()),
                    window,
                    cx,
                );
                if let Some(st) = &self.store {
                    let _ = st.record_recent_file(path, "sql");
                }
                self.set_notice(format!("Opened {title}"), cx);
            }
            Err(err) => {
                self.push_log(OutputLevel::Error, format!("Failed to open {path}: {err}"));
                cx.notify();
            }
        }
    }

    fn paste_sql_into_console(&mut self, sql: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(con) = self.active_or_last_console() {
            con.update(cx, |c, cx| c.set_sql_text(sql, window, cx));
            self.set_notice("Pasted query from history into active console", cx);
        } else {
            let ds = self.default_datasource();
            let _ = self.open_console_tab(None, "console.sql".into(), sql, ds, None, window, cx);
        }
    }

    fn open_dump_dialog_for(
        &mut self,
        cfg: DataSourceConfig,
        initial_schema: Option<String>,
        initial_tables: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let catalog = self.hooks.catalog_store.clone();
        let dump_hook = self.hooks.dump_database.clone();
        let cancel_hook = self.hooks.cancel_dump.clone();
        let weak_start = cx.weak_entity();
        let on_start: Option<StartDumpCb> = dump_hook.map(|hook| {
            let cb: StartDumpCb = Rc::new(move |ds_cfg, opts, mut on_progress, cx| {
                let ds_name = ds_cfg.name.clone();
                let engine_label = opts.engine.label();
                let out_display = opts.output_path.display().to_string();
                let _ = weak_start.update(cx, |this, cx| {
                    this.push_log(
                        OutputLevel::Info,
                        format!("Starting {engine_label} SQL dump for '{ds_name}' → {out_display}"),
                    );
                    this.set_notice(format!("Dumping '{ds_name}' to .sql…"), cx);
                });
                let weak_done = weak_start.clone();
                hook(
                    ds_cfg,
                    opts,
                    Box::new(move |prog, cx| {
                        if prog.done {
                            let _ = weak_done.update(cx, |this, cx| {
                                if prog.cancelled {
                                    this.push_log(
                                        OutputLevel::Warn,
                                        format!("SQL dump cancelled for '{ds_name}'"),
                                    );
                                    this.set_notice(
                                        format!("SQL dump cancelled for '{ds_name}'"),
                                        cx,
                                    );
                                } else if let Some(err) = &prog.error {
                                    this.push_log(
                                        OutputLevel::Error,
                                        format!("SQL dump failed for '{ds_name}': {err}"),
                                    );
                                    this.set_notice(format!("Dump failed: {err}"), cx);
                                } else {
                                    let kb = prog.bytes_written as f64 / 1024.0;
                                    let msg = format!(
                                        "Dumped '{ds_name}' ({} rows, {kb:.1} KB) → {}",
                                        prog.rows_written,
                                        prog.output_path.display()
                                    );
                                    this.push_log(OutputLevel::Info, msg.clone());
                                    this.set_notice(msg, cx);
                                }
                            });
                        }
                        on_progress(prog, cx);
                    }),
                    cx,
                );
            });
            cb
        });
        let on_cancel: Option<CancelDumpCb> = cancel_hook.map(|hook| {
            let cb: CancelDumpCb = Rc::new(move |ds_id, cx| {
                hook(ds_id, cx);
            });
            cb
        });
        let weak_open = cx.weak_entity();
        let on_open_sql: Option<OpenSqlFileCb> = Some(Rc::new(move |path, ds_cfg, window, cx| {
            let weak = weak_open.clone();
            window.defer(cx, move |window, cx| {
                window.close_dialog(cx);
                let _ = weak.update(cx, |this, cx| {
                    const MAX_PREVIEW_BYTES: u64 = 512 * 1024;
                    let total_size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                    let content_res = std::fs::File::open(&path).and_then(|file| {
                        use std::io::Read as _;
                        let mut buf = Vec::new();
                        file.take(MAX_PREVIEW_BYTES).read_to_end(&mut buf)?;
                        let mut text = String::from_utf8_lossy(&buf).into_owned();
                        if total_size > MAX_PREVIEW_BYTES {
                            text.push_str(&format!(
                                "\n\n-- [Preview truncated at 512 KiB of {:.1} MiB — full dump saved at {}]\n",
                                total_size as f64 / (1024.0 * 1024.0),
                                path.display()
                            ));
                        }
                        Ok(text)
                    });
                    match content_res {
                        Ok(text) => {
                            let title = path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("dump.sql")
                                .to_string();
                            let path_str = path.to_string_lossy().into_owned();
                            let _ = this.open_console_tab(
                                None,
                                title.clone(),
                                text,
                                Some(ds_cfg),
                                Some(path_str),
                                window,
                                cx,
                            );
                            this.set_notice(format!("Opened {title}"), cx);
                        }
                        Err(err) => {
                            this.push_log(
                                OutputLevel::Error,
                                format!("Failed to open dump {}: {err}", path.display()),
                            );
                            this.set_notice(format!("Failed to open dump: {err}"), cx);
                        }
                    }
                });
            });
        }));
        open_dump_sql_dialog(
            cfg,
            initial_schema,
            initial_tables,
            catalog,
            on_start,
            on_cancel,
            on_open_sql,
            window,
            cx,
        );
    }

    fn open_schema_picker(
        &mut self,
        cfg: DataSourceConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let catalog = self.hooks.catalog_store.clone();
        let on_fetch: Option<FetchSchemasCb> = self.hooks.discover_schemas.clone().map(|hook| {
            let cb: FetchSchemasCb = Rc::new(move |ds_cfg, done, cx| {
                hook(ds_cfg, done, cx);
            });
            cb
        });
        let weak = cx.weak_entity();
        let cfg_apply = cfg.clone();
        open_schema_picker_dialog(
            cfg,
            catalog,
            on_fetch,
            Rc::new(move |selected, and_refresh, _w, cx| {
                let weak = weak.clone();
                let cfg_done = cfg_apply.clone();
                cx.defer(move |cx| {
                    let _ = weak.update(cx, |this, cx| {
                        if let Some(cat) = this.hooks.catalog_store.clone() {
                            match cat.set_schemas_visibility(cfg_done.id, &selected) {
                                Ok(()) => {
                                    this.explorer.update(cx, |e, cx| e.reload_catalog(cx));
                                    this.set_notice(
                                        format!(
                                            "Selected {} schema(s) for '{}'",
                                            selected.len(),
                                            cfg_done.name
                                        ),
                                        cx,
                                    );
                                    // Prune cached objects & FTS entries of deselected/hidden schemas
                                    // asynchronously off the UI thread so `catalog.db` stays small and fast.
                                    let cat_prune = cat.clone();
                                    let prune_ds = cfg_done.id;
                                    let ds_name_prune = cfg_done.name.clone();
                                    cx.background_executor()
                                        .spawn(async move {
                                            if let Ok(pruned) =
                                                cat_prune.prune_hidden_objects(prune_ds)
                                                && pruned > 0
                                            {
                                                tracing::info!(
                                                    ds = %ds_name_prune,
                                                    pruned_objects = pruned,
                                                    "pruned cached objects from deselected schemas"
                                                );
                                            }
                                        })
                                        .detach();
                                    if and_refresh {
                                        this.trigger_refresh(cfg_done, cx);
                                    }
                                }
                                Err(err) => {
                                    this.push_log(
                                        OutputLevel::Error,
                                        format!("Failed to save schema selection: {err}"),
                                    );
                                    cx.notify();
                                }
                            }
                        }
                    });
                });
            }),
            window,
            cx,
        );
    }

    fn trigger_lazy_schema_introspect(
        &mut self,
        cfg: DataSourceConfig,
        schema_name: String,
        cx: &mut Context<Self>,
    ) {
        let Some(hook) = self.hooks.introspect_schema.clone() else {
            return;
        };
        let ds_id = cfg.id;
        let schema_done = schema_name.clone();
        self.explorer.update(cx, |e, cx| {
            e.set_schema_syncing(ds_id, &schema_name, true, cx)
        });
        let weak = cx.weak_entity();
        hook(
            cfg,
            schema_name,
            Box::new(move |res, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.explorer.update(cx, |e, cx| {
                        e.set_schema_syncing(ds_id, &schema_done, false, cx);
                        if res.ok {
                            e.reload_catalog(cx);
                        }
                    });
                    if res.ok {
                        this.set_notice(res.message, cx);
                    } else {
                        this.push_log(OutputLevel::Warn, res.message);
                    }
                });
            }),
            cx,
        );
    }

    fn run_explain(
        &mut self,
        sql: String,
        ds_opt: Option<DataSourceConfig>,
        analyze: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ds) = ds_opt else {
            self.set_notice("Select a Data Source to run EXPLAIN", cx);
            return;
        };
        let Some(hook) = self.hooks.explain_sql.clone() else {
            self.set_notice("Explain provider hook unavailable", cx);
            return;
        };
        self.open_bottom_drawer("Explain", window, cx);
        let weak = cx.weak_entity();
        hook(
            ds,
            sql,
            analyze,
            Box::new(move |res, cx| {
                let _ = weak.update(cx, |this, cx| match res {
                    Ok(plan) => {
                        this.explain.update(cx, |e, cx| e.set_plan(plan, cx));
                        this.set_notice("Execution plan loaded", cx);
                    }
                    Err(err) => {
                        this.push_log(OutputLevel::Error, format!("EXPLAIN failed: {err}"));
                        this.status_message = SharedString::from(err);
                        cx.notify();
                    }
                });
            }),
            cx,
        );
    }

    fn run_sql_from_console(
        &mut self,
        tab_id: String,
        raw_sql: String,
        ds_opt: Option<DataSourceConfig>,
        entire_script: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ds) = ds_opt else {
            self.set_notice("Select or create a Data Source before executing SQL", cx);
            return;
        };
        if self.hooks.execute_sql.is_none() {
            self.set_notice("Query executor hook unavailable", cx);
            return;
        }

        let (use_params, prev_vals) = self
            .find_console(&tab_id)
            .map(|c| {
                (
                    c.read(cx).use_parameters(),
                    c.read(cx).param_cache().clone(),
                )
            })
            .unwrap_or((true, HashMap::new()));

        let extracted = if use_params {
            extract_parameters(&raw_sql)
        } else {
            Vec::new()
        };

        if !extracted.is_empty() {
            let weak = cx.weak_entity();
            let tab_id_c = tab_id.clone();
            let raw_c = raw_sql.clone();
            let ds_c = ds.clone();
            open_param_dialog(
                extracted,
                &prev_vals,
                Rc::new(move |vals, window, cx| {
                    let weak = weak.clone();
                    let tab_id_c = tab_id_c.clone();
                    let raw_c = raw_c.clone();
                    let ds_c = ds_c.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            if let Some(con) = this.find_console(&tab_id_c) {
                                con.update(cx, |c, _| c.update_param_cache(vals.clone()));
                            }
                            this.open_bottom_drawer("Results", window, cx);
                            this.dispatch_statements(
                                tab_id_c,
                                raw_c,
                                ds_c,
                                entire_script,
                                vals,
                                cx,
                            );
                        });
                    });
                }),
                window,
                cx,
            );
            return;
        }

        let upper = raw_sql.trim_start().to_ascii_uppercase();
        let dangerous_code = rudmes_sql::is_dangerous_mutation(&raw_sql, ds.dialect);
        if (dangerous_code.is_some()
            || upper.starts_with("DROP ")
            || upper.starts_with("TRUNCATE "))
            && !ds.read_only
        {
            let label = if let Some(code) = dangerous_code {
                format!("Unsafe Mutation ({code})")
            } else if upper.starts_with("DROP ") {
                "Execute DROP".to_string()
            } else {
                "Execute TRUNCATE".to_string()
            };
            let desc = if dangerous_code.is_some() {
                let preview = rudmes_sql::preview_dml_as_select(&raw_sql)
                    .map(|p| format!(" — consider previewing first: {p}"))
                    .unwrap_or_default();
                format!("{}{preview}", raw_sql.lines().next().unwrap_or(&raw_sql))
            } else {
                raw_sql.lines().next().unwrap_or(&raw_sql).to_string()
            };
            let weak = cx.weak_entity();
            let tid_d = tab_id.clone();
            let sql_d = raw_sql.clone();
            let ds_d = ds.clone();
            open_destructive_confirm_dialog(
                label,
                desc,
                ds.env_tag.is_production(),
                Rc::new(move |window, cx| {
                    let weak = weak.clone();
                    let tid_d = tid_d.clone();
                    let sql_d = sql_d.clone();
                    let ds_d = ds_d.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.open_bottom_drawer("Results", window, cx);
                            this.dispatch_statements(
                                tid_d,
                                sql_d,
                                ds_d,
                                entire_script,
                                HashMap::new(),
                                cx,
                            );
                        });
                    });
                }),
                window,
                cx,
            );
            return;
        }

        self.open_bottom_drawer("Results", window, cx);
        self.dispatch_statements(tab_id, raw_sql, ds, entire_script, HashMap::new(), cx);
    }

    fn dispatch_statements(
        &mut self,
        tab_id: String,
        raw_sql: String,
        ds: DataSourceConfig,
        _entire_script: bool,
        param_vals: HashMap<String, String>,
        cx: &mut Context<Self>,
    ) {
        if self.hooks.execute_sql.is_none() {
            return;
        }

        // Always split through `split_statements` so multi-statement selections
        // (e.g. highlighting 2+ queries and pressing `⌘↩`) execute sequentially
        // just like full scripts in DataGrip, while single expressions still fall back cleanly.
        let mut stmts: Vec<String> = split_statements(&raw_sql, ds.dialect)
            .into_iter()
            .map(|s| s.sql)
            .collect();
        if stmts.is_empty() && !raw_sql.trim().is_empty() {
            stmts.push(raw_sql.trim().to_string());
        }
        if stmts.is_empty() {
            return;
        }

        let timeout_secs = ds.effective_query_timeout_secs();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        self.register_active_run(
            tab_id.clone(),
            ActiveRunInfo {
                ds_id: ds.id,
                ds_name: ds.name.clone(),
                started_at: Instant::now(),
                timeout_secs,
                cancelling: false,
                cancel_flag: cancel_flag.clone(),
            },
            cx,
        );

        if let Some(con) = self.find_console(&tab_id) {
            con.update(cx, |c, cx| {
                c.set_running_with_meta(true, timeout_secs, Some((1, stmts.len())), cx)
            });
        }

        self.dispatch_statement_at(
            tab_id,
            Rc::new(stmts),
            0,
            ds,
            Rc::new(param_vals),
            cancel_flag,
            cx,
        );
    }

    fn register_active_run(&mut self, key: String, info: ActiveRunInfo, cx: &mut Context<Self>) {
        self.active_runs.insert(key, info);
        if self.status_timer_task.is_none() {
            self.status_timer_task = Some(cx.spawn(async move |weak, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(250))
                        .await;
                    let keep = weak
                        .update(cx, |this, cx| {
                            if !this.active_runs.is_empty() {
                                cx.notify();
                                true
                            } else {
                                this.status_timer_task = None;
                                false
                            }
                        })
                        .unwrap_or(false);
                    if !keep {
                        break;
                    }
                }
            }));
        }
        cx.notify();
    }

    fn finish_active_run(&mut self, key: &str, cx: &mut Context<Self>) {
        self.active_runs.remove(key);
        if self.active_runs.is_empty() {
            self.status_timer_task = None;
            self.results.update(cx, |r, cx| r.clear_executing(cx));
        }
        cx.notify();
    }

    /// Executes statements strictly sequentially (stmt N completes before stmt N+1 starts,
    /// halting on error or cancellation), opening a separate Results tab for each statement.
    #[allow(clippy::too_many_arguments)]
    fn dispatch_statement_at(
        &mut self,
        tab_id: String,
        stmts: Rc<Vec<String>>,
        idx: usize,
        ds: DataSourceConfig,
        param_vals: Rc<HashMap<String, String>>,
        cancel_flag: Arc<AtomicBool>,
        cx: &mut Context<Self>,
    ) {
        let Some(exec_hook) = self.hooks.execute_sql.clone() else {
            self.finish_active_run(&tab_id, cx);
            return;
        };
        if cancel_flag.load(Ordering::SeqCst) {
            if let Some(con) = self.find_console(&tab_id) {
                con.update(cx, |c, cx| c.set_running(false, cx));
            }
            self.finish_active_run(&tab_id, cx);
            return;
        }
        let Some(stmt_sql) = stmts.get(idx).cloned() else {
            if let Some(con) = self.find_console(&tab_id) {
                con.update(cx, |c, cx| c.set_running(false, cx));
            }
            self.finish_active_run(&tab_id, cx);
            return;
        };

        let (bound_sql, bound_vals) = if param_vals.is_empty() {
            (stmt_sql, Vec::new())
        } else {
            bind_parameters(&stmt_sql, ds.dialect, &param_vals)
        };
        let total = stmts.len();
        let timeout_secs = ds.effective_query_timeout_secs();
        if let Some(con) = self.find_console(&tab_id) {
            con.update(cx, |c, cx| {
                c.set_running_with_meta(true, timeout_secs, Some((idx + 1, total)), cx)
            });
        }
        self.results.update(cx, |r, cx| {
            r.set_executing(
                ExecutingQueryState {
                    ds_id: ds.id,
                    ds_name: ds.name.clone(),
                    sql_preview: bound_sql.clone(),
                    started_at: Instant::now(),
                    timeout_secs,
                    stmt_index: idx,
                    stmt_total: total,
                    cancelling: false,
                },
                cx,
            );
        });
        let reuse_unpinned = idx == 0;
        let weak = cx.weak_entity();
        let tid = tab_id.clone();
        let ds_c = ds.clone();
        let bound_vals_for_tab = bound_vals.clone();
        let stream_tab_id = Rc::new(std::cell::Cell::new(None::<u64>));
        let streamed_rows = Rc::new(std::cell::Cell::new(0usize));
        let cancel_flag_cb = cancel_flag.clone();

        exec_hook(
            ds_c.clone(),
            bound_sql.clone(),
            bound_vals,
            Box::new(move |outcome, cx| {
                let _ = weak.update(cx, |this, cx| {
                    let chunk_len = outcome.rows.len();
                    if outcome.is_append
                        && let Some(existing_tab) = stream_tab_id.get()
                    {
                        if chunk_len > 0 || outcome.is_done {
                            streamed_rows.set(streamed_rows.get().saturating_add(chunk_len));
                            this.results.update(cx, |r, cx| {
                                r.append_batch_to_tab(
                                    existing_tab,
                                    outcome.rows,
                                    outcome.exec_ms,
                                    outcome.fetch_ms,
                                    outcome.affected_rows,
                                    cx,
                                );
                            });
                        }
                    } else {
                        streamed_rows.set(chunk_len);
                        let tab = ResultTab {
                            id: 0,
                            title: outcome.title.clone(),
                            pinned: false,
                            sql_preview: outcome.sql.clone(),
                            data_source: Some(ds_c.clone()),
                            bound_params: bound_vals_for_tab.clone(),
                            refreshing: !outcome.is_done,
                            columns: outcome.columns,
                            rows: outcome.rows,
                            affected_rows: outcome.affected_rows,
                            exec_ms: outcome.exec_ms,
                            fetch_ms: outcome.fetch_ms,
                            error: outcome.error.clone(),
                            error_location: outcome.error_location,
                            timed_out: outcome.timed_out,
                            timed_out_secs: outcome.timed_out.then_some(timeout_secs),
                            source_tab_id: Some(tid.clone()),
                        };
                        let assigned = this
                            .results
                            .update(cx, |r, cx| r.push_result_with_mode(tab, reuse_unpinned, cx));
                        stream_tab_id.set(Some(assigned));
                    }

                    if !outcome.is_done {
                        return;
                    }
                    if let Some(existing_tab) = stream_tab_id.get() {
                        this.results
                            .update(cx, |r, cx| r.set_tab_refreshing(existing_tab, false, cx));
                    }

                    let status = if outcome.error.is_none() {
                        "ok"
                    } else if outcome.timed_out {
                        "timeout"
                    } else if outcome.cancelled {
                        "cancelled"
                    } else {
                        "error"
                    };
                    if let Some(hist) = &this.hooks.history_store {
                        let _ = hist.record_execution(&rudmes_storage::ExecutionLogRecord {
                            ds_id: ds_c.id,
                            ds_name: &ds_c.name,
                            raw_sql: &outcome.sql,
                            scrub_literals: ds_c.disable_literal_history,
                            status,
                            duration_ms: outcome.exec_ms,
                            row_count: outcome
                                .affected_rows
                                .map(|n| n as i64)
                                .or(Some(streamed_rows.get() as i64)),
                            error_message: outcome.error.as_deref(),
                        });
                    }
                    this.history.update(cx, |h, cx| h.reload(cx));

                    if outcome.cancelled || outcome.timed_out || outcome.error.is_some() {
                        if let Some(con) = this.find_console(&tid) {
                            con.update(cx, |c, cx| c.set_running(false, cx));
                        }
                        this.finish_active_run(&tid, cx);
                        let err = outcome
                            .error
                            .unwrap_or_else(|| "Query cancelled".to_string());
                        let msg = if total > 1 {
                            format!("Stopped at statement {}/{total}: {err}", idx + 1)
                        } else {
                            err
                        };
                        let lvl = if outcome.timed_out || outcome.cancelled {
                            OutputLevel::Warn
                        } else {
                            OutputLevel::Error
                        };
                        this.push_log(lvl, msg.clone());
                        this.status_message = SharedString::from(msg);
                        this.refresh_services(cx);
                        this.refresh_telemetry(cx);
                        return;
                    }

                    if idx + 1 < total && !cancel_flag_cb.load(Ordering::SeqCst) {
                        let next_idx = idx + 1;
                        let weak_next = cx.weak_entity();
                        let tid_next = tid.clone();
                        let stmts_next = stmts.clone();
                        let ds_next = ds_c.clone();
                        let params_next = param_vals.clone();
                        let cflag_next = cancel_flag_cb.clone();
                        this.set_notice(format!("Running statement {}/{total}…", next_idx + 1), cx);
                        cx.defer(move |cx| {
                            let _ = weak_next.update(cx, |this, cx| {
                                this.dispatch_statement_at(
                                    tid_next,
                                    stmts_next,
                                    next_idx,
                                    ds_next,
                                    params_next,
                                    cflag_next,
                                    cx,
                                );
                            });
                        });
                        return;
                    }

                    if let Some(con) = this.find_console(&tid) {
                        con.update(cx, |c, cx| c.set_running(false, cx));
                    }
                    this.finish_active_run(&tid, cx);
                    let summary = if total > 1 {
                        format!(
                            "Executed {total} statements (last in {:.1} ms, {} rows)",
                            outcome.exec_ms,
                            streamed_rows.get()
                        )
                    } else {
                        format!(
                            "Executed in {:.1} ms ({} rows)",
                            outcome.exec_ms,
                            streamed_rows.get()
                        )
                    };
                    this.set_notice(summary, cx);
                    this.refresh_services(cx);
                    this.refresh_telemetry(cx);
                });
            }),
            cx,
        );
    }

    fn refresh_result_tab(
        &mut self,
        tab_id: u64,
        sql: String,
        ds_opt: Option<DataSourceConfig>,
        params: Vec<SqlValue>,
        cx: &mut Context<Self>,
    ) {
        let Some(ds) = ds_opt else {
            self.set_notice("Active result tab has no associated Data Source", cx);
            return;
        };
        let Some(exec_hook) = self.hooks.execute_sql.clone() else {
            self.set_notice("Query executor hook unavailable", cx);
            return;
        };
        let run_key = format!("refresh-tab-{tab_id}");
        let timeout_secs = ds.effective_query_timeout_secs();
        self.register_active_run(
            run_key.clone(),
            ActiveRunInfo {
                ds_id: ds.id,
                ds_name: ds.name.clone(),
                started_at: Instant::now(),
                timeout_secs,
                cancelling: false,
                cancel_flag: Arc::new(AtomicBool::new(false)),
            },
            cx,
        );
        self.results.update(cx, |r, cx| {
            r.set_tab_refreshing(tab_id, true, cx);
            r.set_executing(
                ExecutingQueryState {
                    ds_id: ds.id,
                    ds_name: ds.name.clone(),
                    sql_preview: sql.clone(),
                    started_at: Instant::now(),
                    timeout_secs,
                    stmt_index: 0,
                    stmt_total: 1,
                    cancelling: false,
                },
                cx,
            );
        });
        self.set_notice("Refreshing active result tab…", cx);

        let weak = cx.weak_entity();
        let ds_c = ds.clone();
        let first_chunk = Rc::new(std::cell::Cell::new(true));
        let streamed_rows = Rc::new(std::cell::Cell::new(0usize));

        exec_hook(
            ds_c.clone(),
            sql,
            params,
            Box::new(move |outcome, cx| {
                let _ = weak.update(cx, |this, cx| {
                    let chunk_len = outcome.rows.len();
                    if first_chunk.replace(false) {
                        streamed_rows.set(chunk_len);
                        this.results.update(cx, |r, cx| {
                            r.replace_tab_result(
                                tab_id,
                                outcome.columns,
                                outcome.rows,
                                outcome.affected_rows,
                                outcome.exec_ms,
                                outcome.fetch_ms,
                                outcome.error.clone(),
                                outcome.error_location,
                                outcome.timed_out,
                                outcome.timed_out.then_some(timeout_secs),
                                outcome.is_done,
                                cx,
                            );
                        });
                    } else if chunk_len > 0 || outcome.is_done {
                        streamed_rows.set(streamed_rows.get().saturating_add(chunk_len));
                        this.results.update(cx, |r, cx| {
                            r.append_batch_to_tab(
                                tab_id,
                                outcome.rows,
                                outcome.exec_ms,
                                outcome.fetch_ms,
                                outcome.affected_rows,
                                cx,
                            );
                            if outcome.is_done {
                                r.set_tab_refreshing(tab_id, false, cx);
                            }
                        });
                    }

                    if !outcome.is_done {
                        return;
                    }
                    this.finish_active_run(&run_key, cx);
                    let status = if outcome.error.is_none() {
                        "ok"
                    } else {
                        "error"
                    };
                    if let Some(hist) = &this.hooks.history_store {
                        let _ = hist.record_execution(&rudmes_storage::ExecutionLogRecord {
                            ds_id: ds_c.id,
                            ds_name: &ds_c.name,
                            raw_sql: &outcome.sql,
                            scrub_literals: ds_c.disable_literal_history,
                            status,
                            duration_ms: outcome.exec_ms,
                            row_count: outcome
                                .affected_rows
                                .map(|n| n as i64)
                                .or(Some(streamed_rows.get() as i64)),
                            error_message: outcome.error.as_deref(),
                        });
                    }
                    this.history.update(cx, |h, cx| h.reload(cx));
                    if let Some(err) = outcome.error {
                        this.push_log(OutputLevel::Error, err.clone());
                        this.status_message = SharedString::from(err);
                    } else {
                        this.set_notice(
                            format!(
                                "Refreshed active tab in {:.1} ms ({} rows)",
                                outcome.exec_ms,
                                streamed_rows.get()
                            ),
                            cx,
                        );
                    }
                    this.refresh_services(cx);
                    this.refresh_telemetry(cx);
                });
            }),
            cx,
        );
    }

    fn adjust_zoom(&mut self, next_scale: f32, window: &mut Window, cx: &mut Context<Self>) {
        let applied = apply_zoom_scale(next_scale, window, cx);
        self.zoom_scale = applied;
        if let Some(store) = &self.store {
            let _ = store.set_setting("ui_zoom_scale", &applied);
        }
        let pct = (applied * 100.0).round() as i32;
        self.set_notice(format!("Zoom {pct}% (⌘+ / ⌘- / ⌘0)"), cx);
    }

    fn open_settings_dialog_on(
        &mut self,
        initial_tab: SettingsTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let preset = if cx.theme().mode.is_dark() {
            ThemePreset::Dark
        } else {
            ThemePreset::Light
        };
        let initial_ai = self.ai_settings.read().clone();
        let has_key = initial_ai.has_saved_api_key;
        let ai_available = self.hooks.ai_prompt.is_some();
        let copilot_auth = self.hooks.copilot_auth.clone();
        let weak = cx.weak_entity();
        open_settings_dialog(
            preset,
            initial_tab,
            initial_ai,
            has_key,
            ai_available,
            copilot_auth,
            Some(Rc::new(move |req, _w, cx| {
                let weak = weak.clone();
                cx.defer(move |cx| {
                    let _ = weak.update(cx, |this, cx| match (this.hooks.save_ai_settings)(req) {
                        Ok(saved) => {
                            let label = if saved.enabled {
                                format!("AI enabled ({})", saved.backend.label())
                            } else {
                                "AI disabled (0 MB idle overhead)".to_string()
                            };
                            *this.ai_settings.write() = saved;
                            this.set_notice(format!("Saved AI settings — {label}"), cx);
                        }
                        Err(err) => {
                            this.push_log(
                                OutputLevel::Error,
                                format!("Failed saving AI settings: {err}"),
                            );
                            this.status_message = SharedString::from(format!("Error: {err}"));
                            cx.notify();
                        }
                    });
                });
            })),
            window,
            cx,
        );
    }

    fn cancel_ds_query(&mut self, ds_id: DataSourceId, cx: &mut Context<Self>) {
        let mut already_cancelling = false;
        for info in self.active_runs.values_mut() {
            if info.ds_id == ds_id {
                info.cancel_flag.store(true, Ordering::SeqCst);
                if info.cancelling {
                    already_cancelling = true;
                }
                info.cancelling = true;
            }
        }
        if already_cancelling {
            self.force_stop_ds_query(ds_id, cx);
            return;
        }
        self.results
            .update(cx, |r, cx| r.mark_executing_cancelling(ds_id, cx));
        for (_, w) in &self.consoles {
            if let Some(con) = w.upgrade()
                && con.read(cx).data_source().is_some_and(|d| d.id == ds_id)
            {
                con.update(cx, |c, cx| c.mark_cancelling(cx));
            }
        }
        self.set_notice(
            "Cancelling query on server… (click Force Stop if stuck)",
            cx,
        );
        if let Some(hook) = self.hooks.cancel_query.clone() {
            let weak = cx.weak_entity();
            hook(
                ds_id,
                Box::new(move |res, cx| {
                    let _ = weak.update(cx, |this, cx| match res {
                        Ok(()) => this.set_notice("Sent server-side query cancel", cx),
                        Err(err) => {
                            this.push_log(OutputLevel::Warn, format!("Cancel failed: {err}"));
                            this.set_notice(
                                format!("Soft cancel failed ({err}) — click Force Stop to terminate session"),
                                cx,
                            );
                        }
                    });
                }),
                cx,
            );
        }
    }

    fn force_stop_ds_query(&mut self, ds_id: DataSourceId, cx: &mut Context<Self>) {
        let keys_to_drop: Vec<String> = self
            .active_runs
            .iter()
            .filter(|(_, info)| info.ds_id == ds_id)
            .map(|(k, info)| {
                info.cancel_flag.store(true, Ordering::SeqCst);
                k.clone()
            })
            .collect();
        for k in keys_to_drop {
            self.finish_active_run(&k, cx);
        }
        for (_, w) in &self.consoles {
            if let Some(con) = w.upgrade()
                && con.read(cx).data_source().is_some_and(|d| d.id == ds_id)
            {
                con.update(cx, |c, cx| c.set_running(false, cx));
            }
        }
        self.set_notice("Force-interrupting DB query & closing stuck socket…", cx);
        if let Some(hook) = self.hooks.force_stop_query.clone() {
            let weak = cx.weak_entity();
            hook(
                ds_id,
                Box::new(move |res, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        match res {
                            Ok(true) => {
                                let msg = "Force-stopped query during Manual Transaction — session marked BROKEN (tx rolled back by server; reset in Services before reconnecting)";
                                this.push_log(OutputLevel::Warn, msg.to_string());
                                this.set_notice(msg, cx);
                            }
                            Ok(false) => {
                                this.push_log(
                                    OutputLevel::Warn,
                                    "Force-stopped query & cleanly reset connection".to_string(),
                                );
                                this.set_notice(
                                    "Force-stopped query & reset session cleanly",
                                    cx,
                                );
                            }
                            Err(err) => {
                                this.push_log(
                                    OutputLevel::Error,
                                    format!("Force stop failed: {err}"),
                                );
                                this.set_notice(format!("Force stop error: {err}"), cx);
                            }
                        }
                        this.refresh_services(cx);
                        this.refresh_telemetry(cx);
                    });
                }),
                cx,
            );
        }
    }

    fn begin_tx_ds(&mut self, ds: DataSourceConfig, cx: &mut Context<Self>) {
        if let Some(hook) = self.hooks.begin_tx.clone() {
            let weak = cx.weak_entity();
            let ds_id = ds.id;
            hook(
                ds,
                Box::new(move |res, cx| {
                    let _ = weak.update(cx, |this, cx| match res {
                        Ok(()) => {
                            this.consoles.retain(|(_, w)| w.upgrade().is_some());
                            let live: Vec<_> = this
                                .consoles
                                .iter()
                                .filter_map(|(_, w)| w.upgrade())
                                .collect();
                            for c in live {
                                if c.read(cx).data_source().is_some_and(|d| d.id == ds_id) {
                                    c.update(cx, |p, cx| p.set_in_transaction(true, cx));
                                }
                            }
                            this.refresh_services(cx);
                            this.set_notice("Manual transaction started", cx);
                        }
                        Err(err) => {
                            this.push_log(OutputLevel::Error, format!("BEGIN failed: {err}"))
                        }
                    });
                }),
                cx,
            );
        }
    }

    fn commit_ds(&mut self, ds_id: DataSourceId, cx: &mut Context<Self>) {
        if let Some(hook) = self.hooks.commit_tx.clone() {
            let weak = cx.weak_entity();
            hook(
                ds_id,
                Box::new(move |res, cx| {
                    let _ = weak.update(cx, |this, cx| match res {
                        Ok(()) => {
                            this.consoles.retain(|(_, w)| w.upgrade().is_some());
                            let live: Vec<_> = this
                                .consoles
                                .iter()
                                .filter_map(|(_, w)| w.upgrade())
                                .collect();
                            for c in live {
                                if c.read(cx).data_source().is_some_and(|d| d.id == ds_id) {
                                    c.update(cx, |p, cx| p.set_in_transaction(false, cx));
                                }
                            }
                            this.refresh_services(cx);
                            this.set_notice("Transaction committed", cx);
                        }
                        Err(err) => {
                            this.push_log(OutputLevel::Error, format!("COMMIT failed: {err}"))
                        }
                    });
                }),
                cx,
            );
        }
    }

    fn rollback_ds(&mut self, ds_id: DataSourceId, cx: &mut Context<Self>) {
        if let Some(hook) = self.hooks.rollback_tx.clone() {
            let weak = cx.weak_entity();
            hook(
                ds_id,
                Box::new(move |res, cx| {
                    let _ = weak.update(cx, |this, cx| match res {
                        Ok(()) => {
                            this.consoles.retain(|(_, w)| w.upgrade().is_some());
                            let live: Vec<_> = this
                                .consoles
                                .iter()
                                .filter_map(|(_, w)| w.upgrade())
                                .collect();
                            for c in live {
                                if c.read(cx).data_source().is_some_and(|d| d.id == ds_id) {
                                    c.update(cx, |p, cx| p.set_in_transaction(false, cx));
                                }
                            }
                            this.refresh_services(cx);
                            this.set_notice("Transaction rolled back", cx);
                        }
                        Err(err) => {
                            this.push_log(OutputLevel::Error, format!("ROLLBACK failed: {err}"))
                        }
                    });
                }),
                cx,
            );
        }
    }

    fn disconnect_ds(&mut self, ds_id: DataSourceId, cx: &mut Context<Self>) {
        if let Some(hook) = self.hooks.disconnect_ds.clone() {
            let weak = cx.weak_entity();
            hook(
                ds_id,
                Box::new(move |_res, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.refresh_services(cx);
                        this.refresh_telemetry(cx);
                        this.set_notice("Session disconnected", cx);
                    });
                }),
                cx,
            );
        }
    }

    fn refresh_services(&mut self, cx: &mut Context<Self>) {
        let rows = (self.hooks.list_services)();
        self.services.update(cx, |s, cx| s.set_rows(rows, cx));
    }

    fn reload_datasources(&mut self, cx: &mut Context<Self>) {
        let sources = self
            .hooks
            .datasource_store
            .as_ref()
            .and_then(|s| s.load_all().ok())
            .unwrap_or_default();
        self.explorer
            .update(cx, |exp, cx| exp.set_data_sources(sources, cx));
        self.refresh_services(cx);
        self.telemetry.active_connections = (self.hooks.active_connections)();
    }

    fn open_ds_dialog(
        &mut self,
        existing: Option<(DataSourceScope, DataSourceConfig)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let weak = cx.weak_entity();
        let cb = ConnectionDialogCallbacks {
            parse_url: self.hooks.parse_url.clone(),
            on_test: self.hooks.test_connection.clone(),
            on_save: Rc::new(move |req, _window, cx| {
                let weak = weak.clone();
                cx.defer(move |cx| {
                    let _ = weak.update(cx, |this, cx| match (this.hooks.save_datasource)(req) {
                        Ok(saved) => {
                            this.reload_datasources(cx);
                            this.set_notice(
                                format!("Saved data source '{}' (Keychain secured)", saved.name),
                                cx,
                            );
                            this.trigger_refresh(saved, cx);
                        }
                        Err(err) => {
                            this.push_log(OutputLevel::Error, format!("Save failed: {err}"));
                            this.status_message = SharedString::from(format!("Error: {err}"));
                            cx.notify();
                        }
                    });
                });
            }),
        };
        open_connection_dialog(existing, cb, window, cx);
    }

    fn trigger_refresh(&mut self, config: DataSourceConfig, cx: &mut Context<Self>) {
        let Some(hook) = self.hooks.refresh_datasource.clone() else {
            self.set_notice("Introspection driver hook not configured", cx);
            return;
        };
        let ds_id = config.id;
        self.explorer
            .update(cx, |e, cx| e.set_ds_syncing(ds_id, true, cx));
        self.set_notice(format!("Introspecting '{}'…", config.name), cx);
        let weak = cx.weak_entity();
        hook(
            config,
            Box::new(move |res, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.explorer.update(cx, |e, cx| {
                        e.set_ds_syncing(ds_id, false, cx);
                        if res.ok {
                            e.reload_catalog(cx);
                        }
                    });
                    if res.ok {
                        this.push_log(OutputLevel::Info, res.message.clone());
                    } else {
                        this.push_log(OutputLevel::Error, res.message.clone());
                    }
                    this.refresh_services(cx);
                    this.refresh_telemetry(cx);
                    this.status_message = SharedString::from(res.message);
                    cx.notify();
                });
            }),
            cx,
        );
    }

    fn delete_ds(&mut self, ds_id: DataSourceId, cx: &mut Context<Self>) {
        match (self.hooks.delete_datasource)(ds_id) {
            Ok(()) => {
                self.reload_datasources(cx);
                self.set_notice("Removed data source and cleared Keychain/catalog cache", cx);
            }
            Err(err) => {
                self.push_log(OutputLevel::Error, format!("Delete failed: {err}"));
                cx.notify();
            }
        }
    }

    fn show_quick_doc(&mut self, object_id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cat) = &self.hooks.catalog_store else {
            self.set_notice("Catalog store unavailable", cx);
            return;
        };
        match cat.get_table_detail(object_id) {
            Ok(Some(detail)) => open_quick_doc_dialog(detail, window, cx),
            Ok(None) => self.set_notice("Object not found in local catalog cache", cx),
            Err(err) => {
                self.push_log(OutputLevel::Error, format!("Quick Doc error: {err}"));
                cx.notify();
            }
        }
    }

    fn grid_callbacks(&self, grid_id: String, cx: &mut Context<Self>) -> DataGridCallbacks {
        let weak = cx.weak_entity();
        let gid_reload = grid_id.clone();
        let gid_inspect = grid_id;
        DataGridCallbacks {
            on_reload: Some(Rc::new({
                let w = weak.clone();
                move |ds, sql, count_only, _win, cx| {
                    let gid = gid_reload.clone();
                    let w = w.clone();
                    cx.defer(move |cx| {
                        let _ = w.update(cx, |this, cx| {
                            this.reload_grid_from_server(gid, ds, sql, count_only, cx);
                        });
                    });
                }
            })),
            on_submit_dml: Some(Rc::new({
                let w = weak.clone();
                move |ds, stmts, _win, cx| {
                    let w = w.clone();
                    cx.defer(move |cx| {
                        let _ = w.update(cx, |this, cx| {
                            if let Some(exec) = this.hooks.execute_sql.clone() {
                                for stmt in stmts {
                                    exec(ds.clone(), stmt, Vec::new(), Box::new(|_, _| {}), cx);
                                }
                                this.set_notice("Submitted staged DML statements", cx);
                            }
                        });
                    });
                }
            })),
            on_open_console: Some(Rc::new({
                let w = weak.clone();
                move |ds, sql, window, cx| {
                    let w = w.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = w.update(cx, |this, cx| {
                            let _ = this.open_console_tab(
                                None,
                                "dml_preview.sql".into(),
                                sql,
                                ds,
                                None,
                                window,
                                cx,
                            );
                        });
                    });
                }
            })),
            on_open_fk: Some(Rc::new({
                let w = weak.clone();
                move |ds, table_name, sql, window, cx| {
                    let w = w.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = w.update(cx, |this, cx| {
                            this.open_query_grid(table_name, ds, sql, window, cx);
                        });
                    });
                }
            })),
            on_inspect_cell: Some(Rc::new({
                let w = weak.clone();
                move |cell, col_stats, window, cx| {
                    let gid = gid_inspect.clone();
                    let w = w.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = w.update(cx, |this, cx| {
                            this.active_grid_id = Some(gid);
                            let cname = cell.column_name.clone();
                            this.value_editor
                                .update(cx, |ve, cx| ve.set_cell(cell.clone(), window, cx));
                            this.stats
                                .update(cx, |s, cx| s.set_stats(cname, col_stats, cx));
                            this.set_notice(
                                format!("Selected {} (R{})", cell.column_name, cell.row + 1),
                                cx,
                            );
                        });
                    });
                }
            })),
            on_reclaim_memory: Some(self.hooks.reclaim_memory.clone()),
        }
    }

    fn open_grid_tab(
        &mut self,
        title: String,
        source: GridSource,
        store: Arc<ChunkedColumnStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let gid = format!("grid-{}", self.next_grid_num);
        self.next_grid_num += 1;
        let cbs = self.grid_callbacks(gid.clone(), cx);
        let cat = self.hooks.catalog_store.clone();
        let gid_c = gid.clone();
        let panel =
            cx.new(|cx| DataGridPanel::new(gid_c, title, source, store, cat, cbs, window, cx));
        self.grids.push((gid.clone(), panel.downgrade()));
        self.active_grid_id = Some(gid);
        self.dock_area.update(cx, |area, cx| {
            area.add_panel_view(panel_handle(panel), DockPlacement::Center, None, window, cx);
        });
    }

    fn open_table_grid(&mut self, object_id: i64, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(cat), Some(ds_store), Some(fetch)) = (
            self.hooks.catalog_store.clone(),
            self.hooks.datasource_store.clone(),
            self.hooks.fetch_store.clone(),
        ) else {
            self.set_notice("Data grid requires catalog and driver hooks", cx);
            return;
        };
        let Ok(Some(detail)) = cat.get_table_detail(object_id) else {
            self.set_notice("Table metadata not found in catalog cache", cx);
            return;
        };
        let Ok(all_ds) = ds_store.load_all() else {
            return;
        };
        let Some((_, ds)) = all_ds
            .into_iter()
            .find(|(_, c)| c.id == detail.object.data_source_id)
        else {
            self.set_notice("Parent data source not found", cx);
            return;
        };
        let spec = DataQuerySpec::for_table(
            ds.dialect,
            Some(detail.object.schema_name.clone()),
            detail.object.name.clone(),
        );
        let sql = spec.build_select_sql();
        let pk_metas: Vec<ColumnMeta> = detail
            .columns
            .iter()
            .map(|c| {
                let mut m =
                    ColumnMeta::new(&c.name, &c.data_type, c.nullable, c.primary_key, c.ordinal);
                m.is_generated = c.is_generated;
                m
            })
            .collect();
        let empty = Arc::new(ChunkedColumnStore::new(pk_metas.clone()));
        let title = detail.object.name.clone();
        self.open_grid_tab(
            title,
            GridSource::Table {
                ds: ds.clone(),
                object_id: Some(object_id),
                spec,
            },
            empty,
            window,
            cx,
        );
        let gid = self.active_grid_id.clone().unwrap_or_default();
        let weak = cx.weak_entity();
        self.set_notice(format!("Loading {}…", detail.object.name), cx);
        fetch(
            ds,
            sql,
            Box::new(move |res, cx| {
                let _ = weak.update(cx, |this, cx| match res {
                    Ok(mut store_arc) => {
                        if !pk_metas.is_empty()
                            && let Some(st) = Arc::get_mut(&mut store_arc)
                        {
                            let merged: Vec<ColumnMeta> = st
                                .columns()
                                .iter()
                                .enumerate()
                                .map(|(i, c)| {
                                    let mut m = c.clone();
                                    if let Some(cm) = pk_metas
                                        .iter()
                                        .find(|p| p.name == c.name)
                                        .or_else(|| pk_metas.get(i))
                                    {
                                        m.primary_key = cm.primary_key;
                                        m.is_generated = cm.is_generated;
                                    }
                                    m
                                })
                                .collect();
                            st.set_columns(merged);
                        }
                        if let Some(g) = this.find_grid(&gid) {
                            let rc = store_arc.row_count();
                            g.update(cx, |panel, cx| panel.replace_store(store_arc, cx));
                            this.set_notice(format!("Loaded {rc} rows into Data Grid"), cx);
                        }
                    }
                    Err(err) => {
                        this.push_log(OutputLevel::Error, format!("Table load failed: {err}"));
                        this.status_message = SharedString::from(err);
                        cx.notify();
                    }
                });
            }),
            cx,
        );
    }

    fn open_query_grid(
        &mut self,
        title: String,
        ds: DataSourceConfig,
        sql: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(fetch) = self.hooks.fetch_store.clone() else {
            return;
        };
        let empty = Arc::new(ChunkedColumnStore::new(Vec::new()));
        self.open_grid_tab(
            title,
            GridSource::Query {
                ds: ds.clone(),
                sql: sql.clone(),
            },
            empty,
            window,
            cx,
        );
        let gid = self.active_grid_id.clone().unwrap_or_default();
        let weak = cx.weak_entity();
        fetch(
            ds,
            sql,
            Box::new(move |res, cx| {
                let _ = weak.update(cx, |this, cx| match res {
                    Ok(store_arc) => {
                        if let Some(g) = this.find_grid(&gid) {
                            g.update(cx, |panel, cx| panel.replace_store(store_arc, cx));
                        }
                    }
                    Err(err) => {
                        this.push_log(OutputLevel::Error, format!("FK query failed: {err}"));
                    }
                });
            }),
            cx,
        );
    }

    fn reload_grid_from_server(
        &mut self,
        gid: String,
        ds: DataSourceConfig,
        sql: String,
        count_only: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(fetch) = self.hooks.fetch_store.clone() else {
            return;
        };
        let weak = cx.weak_entity();
        fetch(
            ds,
            sql,
            Box::new(move |res, cx| {
                let _ = weak.update(cx, |this, cx| match res {
                    Ok(store_arc) => {
                        if let Some(g) = this.find_grid(&gid) {
                            if count_only {
                                if let Ok(total) = store_arc.cell_display(0, 0).parse::<u64>() {
                                    g.update(cx, |p, cx| p.set_total_rows(total, cx));
                                }
                            } else {
                                g.update(cx, |p, cx| p.replace_store(store_arc, cx));
                            }
                        }
                    }
                    Err(err) => {
                        this.push_log(OutputLevel::Error, format!("Reload failed: {err}"));
                    }
                });
            }),
            cx,
        );
    }

    /// Opens a file passed via CLI (`rudmes mydb.sqlite | data.csv | query.sql`, `P7-07`).
    pub fn open_cli_path(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let lower = path.to_ascii_lowercase();
        if lower.ends_with(".sql") || lower.ends_with(".ddl") {
            self.open_sql_file(path, window, cx);
        } else {
            self.open_local_data_file(path, window, cx);
        }
    }

    fn open_local_data_file(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let p = std::path::Path::new(path);
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if matches!(ext.as_str(), "sqlite" | "sqlite3" | "db") {
            let mut cfg = DataSourceConfig::new(
                p.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("SQLite File"),
                DialectId::Sqlite,
            );
            cfg.file_path = Some(path.to_string());
            self.open_ds_dialog(Some((DataSourceScope::Global, cfg)), window, cx);
            return;
        }
        match load_local_file(p, DEFAULT_MAX_ROW_CAP) {
            Ok(store) => {
                let title = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("data")
                    .to_string();
                let rows = store.row_count();
                self.open_grid_tab(
                    title.clone(),
                    GridSource::LocalFile {
                        path: path.to_string(),
                    },
                    Arc::new(store),
                    window,
                    cx,
                );
                self.set_notice(
                    format!("Opened {title} ({rows} rows) directly in Data Grid"),
                    cx,
                );
            }
            Err(err) => {
                self.push_log(OutputLevel::Error, format!("Open file failed: {err}"));
                self.status_message = SharedString::from(err.to_string());
                cx.notify();
            }
        }
    }

    fn push_log(&mut self, level: OutputLevel, message: impl Into<String>) {
        let mut log = self.output_log.write();
        if log.len() >= 200 {
            log.remove(0);
        }
        log.push(OutputEntry {
            level,
            timestamp: current_hms(),
            message: message.into(),
        });
    }

    fn set_notice(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        let msg = msg.into();
        self.push_log(OutputLevel::Info, msg.clone());
        self.status_message = SharedString::from(msg);
        cx.notify();
    }

    fn toggle_dock(
        &mut self,
        placement: DockPlacement,
        label: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dock_area.update(cx, |area, cx| {
            area.toggle_dock(placement, window, cx);
        });
        let is_open = self.dock_area.read(cx).is_dock_open(placement);
        self.set_notice(
            format!("{label} {}", if is_open { "shown" } else { "hidden" }),
            cx,
        );
    }

    fn open_bottom_drawer(
        &mut self,
        label: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target_id = self.bottom_panels.get(label).copied();
        let was_closed = !self.dock_area.read(cx).is_dock_open(DockPlacement::Bottom);
        self.dock_area.update(cx, |area, cx| {
            if was_closed {
                area.toggle_dock(DockPlacement::Bottom, window, cx);
            }
            if let Some(pid) = target_id {
                area.select_panel(pid, window, cx);
            }
        });
        self.set_notice(format!("Focused {label} panel"), cx);
    }

    fn refresh_telemetry(&mut self, cx: &mut Context<Self>) {
        self.telemetry.rss_mb = (self.hooks.read_rss_mb)();
        self.telemetry.active_connections = (self.hooks.active_connections)();
        self.telemetry.reduce_motion = cx.reduce_motion();
        cx.notify();
    }

    fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let is_dark = theme.mode.is_dark();
        let theme_icon = if is_dark {
            "icons/sun.svg"
        } else {
            "icons/moon.svg"
        };
        let theme_label = if is_dark { "Light" } else { "Dark" };
        let ink = brutal_ink(is_dark);
        let accent = theme.primary;
        let accent_fg = theme.primary_foreground;
        let fg = theme.foreground;
        let surface = theme.sidebar;
        let mono = theme.mono_font_family.clone();

        TitleBar::new().child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .pr_2()
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .px_2()
                                .py_0p5()
                                .rounded(px(4.0))
                                .border_2()
                                .border_color(ink)
                                .bg(accent)
                                .shadow(brutal_shadow(is_dark, 2.0))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::EXTRA_BOLD)
                                        .text_color(accent_fg)
                                        .child("rudmes"),
                                ),
                        )
                        .child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded(px(3.0))
                                .border_1()
                                .border_color(ink)
                                .bg(surface)
                                .font_family(mono)
                                .font_features(tabular_nums())
                                .text_size(px(10.0))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(fg)
                                .child(concat!("v", env!("CARGO_PKG_VERSION"))),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Button::new("tb-new-conn")
                                .primary()
                                .xsmall()
                                .border_2()
                                .border_color(ink)
                                .shadow(brutal_shadow(is_dark, 2.0))
                                .icon(Icon::empty().path("icons/plus.svg"))
                                .label("Connect")
                                .tooltip(tooltip_with_shortcut(
                                    "New Connection",
                                    SHORTCUT_NEW_CONNECTION,
                                ))
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(NewConnection), cx)
                                }),
                        )
                        .child(
                            Button::new("tb-new-console")
                                .outline()
                                .xsmall()
                                .border_1()
                                .border_color(ink)
                                .icon(Icon::empty().path("icons/square-terminal.svg"))
                                .label("SQL")
                                .tooltip(tooltip_with_shortcut(
                                    "New SQL Console",
                                    SHORTCUT_NEW_CONSOLE,
                                ))
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(NewSqlConsole), cx)
                                }),
                        )
                        .child(
                            Button::new("tb-goto-obj")
                                .outline()
                                .xsmall()
                                .border_1()
                                .border_color(ink)
                                .icon(Icon::empty().path("icons/search.svg"))
                                .label("Find")
                                .tooltip(tooltip_with_shortcut(
                                    "Go to Database Object",
                                    SHORTCUT_GOTO_OBJECT,
                                ))
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(GotoDatabaseObject), cx)
                                }),
                        )
                        .child(
                            Button::new("tb-palette")
                                .outline()
                                .xsmall()
                                .border_1()
                                .border_color(ink)
                                .icon(Icon::empty().path("icons/settings-2.svg"))
                                .label("Commands")
                                .tooltip(tooltip_with_shortcut(
                                    "Command Palette",
                                    SHORTCUT_COMMAND_PALETTE,
                                ))
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(OpenCommandPalette), cx)
                                }),
                        )
                        .child(
                            Button::new("tb-import-data")
                                .ghost()
                                .xsmall()
                                .icon(Icon::empty().path("icons/inbox.svg"))
                                .tooltip("Import CSV / JSON / Excel Data")
                                .on_click(cx.listener(|this, _, w, cx| {
                                    let Some(ds) = this.default_datasource() else {
                                        this.set_notice(
                                            "Create a Data Source first to import data",
                                            cx,
                                        );
                                        return;
                                    };
                                    let weak = cx.weak_entity();
                                    open_import_wizard(
                                        ds,
                                        Rc::new(move |target_ds, stmts, _, cx| {
                                            let weak = weak.clone();
                                            cx.defer(move |cx| {
                                                let _ = weak.update(cx, |this, cx| {
                                                    if let Some(exec) = this.hooks.execute_sql.clone() {
                                                        let count = stmts.len();
                                                        for stmt in stmts {
                                                            exec(
                                                                target_ds.clone(),
                                                                stmt,
                                                                Vec::new(),
                                                                Box::new(|_, _| {}),
                                                                cx,
                                                            );
                                                        }
                                                        this.set_notice(
                                                            format!(
                                                                "Executed {count} import statement(s)"
                                                            ),
                                                            cx,
                                                        );
                                                    }
                                                });
                                            });
                                        }),
                                        w,
                                        cx,
                                    );
                                })),
                        )
                        .child(
                            Button::new("tb-notebook")
                                .ghost()
                                .xsmall()
                                .icon(Icon::empty().path("icons/book-open.svg"))
                                .tooltip("Open SQL Notebook")
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(OpenNotebook), cx)
                                }),
                        )
                        .child(
                            Button::new("tb-ai")
                                .outline()
                                .xsmall()
                                .border_1()
                                .border_color(ink)
                                .icon(Icon::empty().path("icons/bot.svg"))
                                .label("AI")
                                .tooltip(tooltip_with_shortcut(
                                    "AI & Copilot Settings / Prompt",
                                    SHORTCUT_AI_PROMPT,
                                ))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if this.ai_settings.read().enabled {
                                        window.dispatch_action(Box::new(AiInlinePrompt), cx);
                                    } else {
                                        this.open_settings_dialog_on(
                                            SettingsTab::AiCopilot,
                                            window,
                                            cx,
                                        );
                                    }
                                })),
                        )
                        .child(
                            Button::new("tb-settings")
                                .outline()
                                .xsmall()
                                .border_1()
                                .border_color(ink)
                                .icon(Icon::empty().path("icons/sliders-horizontal.svg"))
                                .label("Settings")
                                .tooltip(tooltip_with_shortcut(
                                    "Settings (Theme, Zoom, AI & Copilot)",
                                    SHORTCUT_SETTINGS,
                                ))
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(OpenSettings), cx)
                                }),
                        )
                        .child(
                            Button::new("tb-theme")
                                .outline()
                                .xsmall()
                                .border_1()
                                .border_color(ink)
                                .icon(Icon::empty().path(theme_icon))
                                .label(theme_label)
                                .tooltip(tooltip_with_shortcut(
                                    "Switch Light / Dark Theme",
                                    SHORTCUT_TOGGLE_THEME,
                                ))
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(ToggleTheme), cx)
                                }),
                        ),
                ),
        )
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let is_dark = theme.mode.is_dark();
        let ink = brutal_ink(is_dark);
        let mono = theme.mono_font_family.clone();
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let surface = theme.sidebar;
        let success = theme.success;
        let left_open = self.dock_area.read(cx).is_dock_open(DockPlacement::Left);
        let bottom_open = self.dock_area.read(cx).is_dock_open(DockPlacement::Bottom);
        let right_open = self.dock_area.read(cx).is_dock_open(DockPlacement::Right);

        let hud_text = if self.show_memory_hud {
            let rss_part = self
                .telemetry
                .rss_mb
                .map(|mb| format!("RSS {mb:.1} MB"))
                .unwrap_or_else(|| "RSS n/a".to_string());
            let boot_part = self
                .telemetry
                .startup_ms
                .map(|ms| format!(" · {ms:.0} ms"))
                .unwrap_or_default();
            Some(format!(
                "{rss_part} · {} conn{boot_part}",
                self.telemetry.active_connections
            ))
        } else {
            None
        };

        let active_run_badge = self.active_runs.values().next().map(|run| {
            let elapsed = run.started_at.elapsed().as_secs_f64();
            let text = if run.cancelling {
                format!("Cancelling {} ({elapsed:.1}s)…", run.ds_name)
            } else if run.timeout_secs > 0 {
                format!(
                    "Running on {} • {elapsed:.1}s / {}s",
                    run.ds_name, run.timeout_secs
                )
            } else {
                format!("Running on {} • {elapsed:.1}s", run.ds_name)
            };
            (run.ds_id, run.cancelling, text)
        });

        StatusBar::new()
            .left(
                h_flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        Button::new("sb-left-dock")
                            .ghost()
                            .xsmall()
                            .selected(left_open)
                            .icon(Icon::empty().path("icons/panel-left.svg"))
                            .tooltip(tooltip_with_shortcut(
                                "Toggle Database Explorer",
                                SHORTCUT_LEFT_DOCK,
                            ))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(ToggleLeftDock), cx)
                            }),
                    )
                    .child(
                        Button::new("sb-bottom-dock")
                            .ghost()
                            .xsmall()
                            .selected(bottom_open)
                            .icon(Icon::empty().path("icons/panel-bottom.svg"))
                            .tooltip(tooltip_with_shortcut(
                                "Toggle Bottom Drawer",
                                SHORTCUT_BOTTOM_DOCK,
                            ))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(ToggleBottomDock), cx)
                            }),
                    )
                    .child(
                        Button::new("sb-right-dock")
                            .ghost()
                            .xsmall()
                            .selected(right_open)
                            .icon(Icon::empty().path("icons/panel-right.svg"))
                            .tooltip(tooltip_with_shortcut(
                                "Toggle Right Inspector",
                                SHORTCUT_RIGHT_DOCK,
                            ))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(ToggleRightDock), cx)
                            }),
                    )
                    .child(
                        div()
                            .w(px(7.0))
                            .h(px(7.0))
                            .rounded_full()
                            .border_1()
                            .border_color(ink)
                            .bg(if active_run_badge.is_some() {
                                theme.warning
                            } else {
                                success
                            })
                            .ml_1(),
                    )
                    .when_some(active_run_badge, |row, (ds_id, is_cancelling, label)| {
                        row.child(
                            div()
                                .text_xs()
                                .font_family(mono.clone())
                                .font_features(tabular_nums())
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(if is_cancelling {
                                    theme.danger
                                } else {
                                    theme.warning
                                })
                                .child(label),
                        )
                        .child(
                            Button::new("sb-stop-query")
                                .danger()
                                .xsmall()
                                .icon(Icon::empty().path("icons/square.svg"))
                                .label(if is_cancelling { "Force Stop" } else { "Stop" })
                                .tooltip("Stop active query (⌘F2)")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if is_cancelling {
                                        this.force_stop_ds_query(ds_id, cx);
                                    } else {
                                        this.cancel_ds_query(ds_id, cx);
                                    }
                                })),
                        )
                    })
                    .when(self.active_runs.is_empty(), |row| {
                        row.child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(fg)
                                .child(self.status_message.clone()),
                        )
                    }),
            )
            .right(
                h_flex()
                    .items_center()
                    .gap_2()
                    .when((self.zoom_scale - 1.0).abs() > 0.005, |this| {
                        let pct = (self.zoom_scale * 100.0).round() as i32;
                        this.child(
                            Button::new("sb-zoom-badge")
                                .outline()
                                .xsmall()
                                .bg(surface)
                                .border_1()
                                .border_color(ink)
                                .font_family(mono.clone())
                                .font_features(tabular_nums())
                                .label(format!("{pct}%"))
                                .tooltip(tooltip_with_shortcut(
                                    "Reset Zoom to 100%",
                                    SHORTCUT_ZOOM_RESET,
                                ))
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(ZoomReset), cx);
                                }),
                        )
                    })
                    .when(self.telemetry.reduce_motion, |this| {
                        this.child(div().text_xs().text_color(muted).child("Reduce Motion"))
                    })
                    .when_some(hud_text, |this, text| {
                        this.child(
                            Button::new("sb-memory-hud")
                                .outline()
                                .xsmall()
                                .bg(surface)
                                .border_1()
                                .border_color(ink)
                                .font_family(mono)
                                .font_features(tabular_nums())
                                .icon(Icon::empty().path("icons/memory-stick.svg"))
                                .label(text)
                                .tooltip("Click to reclaim OS memory and refresh RSS reading")
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(ReclaimMemory), cx)
                                }),
                        )
                    }),
            )
    }
}

impl Focusable for WorkspaceShell {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for WorkspaceShell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let bg = theme.background;
        let fg = theme.foreground;

        v_flex()
            .id("rudmes-shell-root")
            .key_context("WorkspaceShell")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(bg)
            .text_color(fg)
            .on_action(cx.listener(|_, _: &OpenCommandPalette, window, cx| {
                open_command_palette(window, cx);
            }))
            .on_action(cx.listener(|this, _: &NewConnection, window, cx| {
                this.open_ds_dialog(None, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NewSqlConsole, window, cx| {
                let ds = this.default_datasource();
                let n = this.next_console_num;
                let _ = this.open_console_tab(
                    None,
                    format!("console_{n}.sql"),
                    "-- Write SQL and press ⌘↩ to run\n".into(),
                    ds,
                    None,
                    window,
                    cx,
                );
                this.set_notice("Opened new SQL console", cx);
            }))
            .on_action(cx.listener(|this, _: &GotoDatabaseObject, window, cx| {
                let weak = cx.weak_entity();
                let cat = this.hooks.catalog_store.clone();
                open_goto_object_dialog(
                    cat,
                    Rc::new(move |oid, window, cx| {
                        let weak = weak.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.show_quick_doc(oid, window, cx);
                            });
                        });
                    }),
                    window,
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &QuickDoc, window, cx| {
                if let Some(oid) = this.explorer.read(cx).selected_object_id() {
                    this.show_quick_doc(oid, window, cx);
                } else {
                    this.set_notice("Select an object in Database Explorer first", cx);
                }
            }))
            .on_action(cx.listener(|this, _: &RefreshCatalog, _, cx| {
                if let Some(cfg) = this.default_datasource() {
                    this.trigger_refresh(cfg, cx);
                } else {
                    this.set_notice("No data sources configured yet", cx);
                }
            }))
            .on_action(cx.listener(|this, _: &DumpDatabase, window, cx| {
                let target = this
                    .active_or_last_console()
                    .and_then(|c| c.read(cx).data_source().cloned())
                    .or_else(|| this.default_datasource());
                if let Some(cfg) = target {
                    this.open_dump_dialog_for(cfg, None, Vec::new(), window, cx);
                } else {
                    this.set_notice("Connect or add a Data Source before dumping to .sql", cx);
                }
            }))
            .on_action(cx.listener(|this, _: &OpenHistory, window, cx| {
                this.history.update(cx, |h, cx| h.reload(cx));
                this.open_bottom_drawer("History", window, cx);
            }))
            .on_action(cx.listener(|this, _: &AttachFolder, window, cx| {
                this.files.update(cx, |f, cx| f.reload(cx));
                this.toggle_dock(DockPlacement::Left, "Files", window, cx);
            }))
            .on_action(cx.listener(|this, _: &TryDemoDb, window, cx| {
                let Some(hook) = this.hooks.seed_demo_db.clone() else {
                    this.set_notice("Demo DB hook unavailable", cx);
                    return;
                };
                this.set_notice("Creating sample SQLite Demo DB…", cx);
                let weak = cx.weak_entity();
                let _ = window;
                hook(
                    Box::new(move |res, cx| {
                        let _ = weak.update(cx, |this, cx| match res {
                            Ok(_cfg) => {
                                this.reload_datasources(cx);
                                this.explorer.update(cx, |e, cx| e.reload_catalog(cx));
                                this.refresh_telemetry(cx);
                                this.set_notice("Demo SQLite DB ready — press ⌘T for SQL Console or ⌘O to search!", cx);
                            }
                            Err(err) => {
                                this.push_log(OutputLevel::Error, format!("Demo DB failed: {err}"));
                                this.status_message = SharedString::from(format!("Demo DB error: {err}"));
                                cx.notify();
                            }
                        });
                    }),
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &ToggleLeftDock, window, cx| {
                this.toggle_dock(DockPlacement::Left, "Explorer", window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleBottomDock, window, cx| {
                this.toggle_dock(DockPlacement::Bottom, "Bottom Drawer", window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleRightDock, window, cx| {
                this.toggle_dock(DockPlacement::Right, "Inspector", window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleTheme, window, cx| {
                let next = if cx.theme().mode.is_dark() { ThemeMode::Light } else { ThemeMode::Dark };
                apply_rudmes_theme(next, Some(window), cx);
                if let Some(store) = &this.store {
                    let mode_str = if next.is_dark() { "dark" } else { "light" };
                    let _ = store.set_setting("theme_mode", &mode_str.to_string());
                }
                this.set_notice(format!("Switched to {} theme", if next.is_dark() { "Dark" } else { "Light" }), cx);
            }))
            .on_action(cx.listener(|this, _: &ZoomIn, window, cx| {
                let next = this.zoom_scale + ZOOM_STEP;
                this.adjust_zoom(next, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ZoomOut, window, cx| {
                let next = this.zoom_scale - ZOOM_STEP;
                this.adjust_zoom(next, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ZoomReset, window, cx| {
                this.adjust_zoom(1.0, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleMemoryHud, _, cx| {
                this.show_memory_hud = !this.show_memory_hud;
                if let Some(store) = &this.store {
                    let _ = store.set_setting("show_memory_hud", &this.show_memory_hud);
                }
                this.refresh_telemetry(cx);
            }))
            .on_action(cx.listener(|this, _: &ReclaimMemory, _, cx| {
                let before = (this.hooks.read_rss_mb)();
                (this.hooks.reclaim_memory)();
                let after = (this.hooks.read_rss_mb)();
                this.telemetry.rss_mb = after;
                let msg = match (before, after) {
                    (Some(b), Some(a)) => format!("Reclaimed OS memory ({b:.1} → {a:.1} MB RSS)"),
                    _ => "Requested OS memory reclaim".to_string(),
                };
                this.set_notice(msg, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowResultsPanel, window, cx| {
                this.open_bottom_drawer("Results", window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowServicesPanel, window, cx| {
                this.refresh_services(cx);
                this.open_bottom_drawer("Services", window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowOutputPanel, window, cx| {
                this.open_bottom_drawer("Output", window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowHistoryPanel, window, cx| {
                this.history.update(cx, |h, cx| h.reload(cx));
                this.open_bottom_drawer("History", window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowExplainPanel, window, cx| {
                this.open_bottom_drawer("Explain", window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowProblemsPanel, window, cx| {
                this.open_bottom_drawer("Problems", window, cx);
            }))
            .on_action(cx.listener(|_, _: &ImportDataGrip, window, cx| {
                let weak = cx.weak_entity();
                open_local_file_dialog(
                    Rc::new(move |path, _w, cx| {
                        let weak = weak.clone();
                        cx.defer(move |cx| {
                            let _ = weak.update(cx, |this, cx| match std::fs::read_to_string(&path) {
                                Ok(xml) => {
                                    let report = rudmes_io::import_datagrip_xml(&xml);
                                    let mut saved = 0usize;
                                    for cfg in report.imported {
                                        if let Some(st) = &this.hooks.datasource_store
                                            && st.upsert(DataSourceScope::Global, &cfg).is_ok()
                                        {
                                            saved += 1;
                                        }
                                    }
                                    this.reload_datasources(cx);
                                    this.set_notice(
                                        format!(
                                            "Imported {saved} DataGrip data source(s) (enter passwords into Keychain); {} skipped",
                                            report.skipped.len()
                                        ),
                                        cx,
                                    );
                                }
                                Err(err) => {
                                    this.push_log(OutputLevel::Error, format!("Import failed: {err}"));
                                    cx.notify();
                                }
                            });
                        });
                    }),
                    window,
                    cx,
                );
            }))
            .on_action(cx.listener(|_, _: &OpenFile, window, cx| {
                let weak = cx.weak_entity();
                open_local_file_dialog(
                    Rc::new(move |path, window, cx| {
                        let weak = weak.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.open_local_data_file(&path, window, cx);
                            });
                        });
                    }),
                    window,
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &ExecuteQuery, window, cx| {
                if let Some(con) = this.active_or_last_console() {
                    window.defer(cx, move |window, cx| {
                        con.update(cx, |c, cx| c.trigger_run(false, window, cx));
                    });
                } else {
                    this.set_notice("Open a SQL Console (⌘T) to run statements", cx);
                }
            }))
            .on_action(cx.listener(|this, _: &RunScript, window, cx| {
                if let Some(con) = this.active_or_last_console() {
                    window.defer(cx, move |window, cx| {
                        con.update(cx, |c, cx| c.trigger_run(true, window, cx));
                    });
                } else {
                    this.set_notice("Open a SQL Console (⌘T) to run scripts", cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CancelQuery, _, cx| {
                if let Some(ds) = this.default_datasource() {
                    this.cancel_ds_query(ds.id, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ColumnsList, _, cx| {
                this.set_notice("Open a Data Grid tab to filter and toggle columns (⌘F12)", cx);
            }))
            .on_action(cx.listener(|this, _: &CommitChanges, _, cx| {
                if let Some(ds) = this.default_datasource() {
                    this.commit_ds(ds.id, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &RollbackChanges, _, cx| {
                if let Some(ds) = this.default_datasource() {
                    this.rollback_ds(ds.id, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleTxMode, _, cx| {
                this.set_notice("Open a SQL Console (⌘T) to toggle Tx mode", cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleBookmark, _, cx| {
                this.set_notice("Open a SQL Console (⌘T) to bookmark lines", cx);
            }))
            .on_action(cx.listener(|this, _: &FormatSql, window, cx| {
                if let Some(con) = this.active_or_last_console() {
                    let only_sel = con.update(cx, |c, cx| c.format_buffer(window, cx));
                    this.set_notice(
                        if only_sel {
                            "Formatted selected SQL"
                        } else {
                            "Formatted SQL buffer"
                        },
                        cx,
                    );
                }
            }))
            .on_action(cx.listener(|this, _: &ScrollFromEditor, window, cx| {
                if let Some(con) = this.active_or_last_console() {
                    let sql = con.read(cx).sql_text(cx);
                    let pos = con.read(cx).cursor_offset(cx);
                    if let Some(ident) = identifier_at_offset(&sql, pos) {
                        this.explorer
                            .update(cx, |ex, cx| ex.focus_object_by_name(&ident, window, cx));
                        this.set_notice(format!("Synced Explorer to '{ident}'"), cx);
                    }
                }
            }))
            .on_action(cx.listener(|this, _: &SelectInDatabaseView, window, cx| {
                this.dock_area
                    .update(cx, |area, cx| area.toggle_dock(DockPlacement::Left, window, cx));
            }))
            .on_action(cx.listener(|this, _: &OpenNotebook, window, cx| {
                let weak_shell = cx.weak_entity();
                let panel = cx.new(|cx| {
                    let weak_nb: WeakEntity<SqlNotebookPanel> = cx.weak_entity();
                    let on_run = Rc::new(move |cell_id: u64, sql: String, _w: &mut Window, cx: &mut App| {
                        let weak_shell = weak_shell.clone();
                        let weak_nb = weak_nb.clone();
                        cx.defer(move |cx| {
                            let _ = weak_shell.update(cx, |this, cx| {
                                let Some(ds) = this.default_datasource() else {
                                    let _ = weak_nb.update(cx, |nb, cx| {
                                        nb.set_cell_output(
                                            cell_id,
                                            NotebookCellOutput {
                                                columns: Vec::new(),
                                                rows: Vec::new(),
                                                status: "Select or create a Data Source first".into(),
                                                is_error: true,
                                            },
                                            cx,
                                        );
                                    });
                                    return;
                                };
                                let Some(exec) = this.hooks.execute_sql.clone() else {
                                    return;
                                };
                                let acc_cols = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
                                let acc_rows = Rc::new(std::cell::RefCell::new(Vec::<Vec<String>>::new()));
                                let nb_target = weak_nb.clone();
                                exec(
                                    ds,
                                    sql,
                                    Vec::new(),
                                    Box::new(move |outcome, cx| {
                                        if !outcome.columns.is_empty() {
                                            *acc_cols.borrow_mut() = outcome.columns;
                                        }
                                        if !outcome.rows.is_empty() {
                                            let mut rows = acc_rows.borrow_mut();
                                            if rows.len() < 100 {
                                                let take = 100 - rows.len();
                                                rows.extend(outcome.rows.into_iter().take(take));
                                            }
                                        }
                                        if !outcome.is_done {
                                            return;
                                        }
                                        let out = if let Some(err) = outcome.error {
                                            NotebookCellOutput {
                                                columns: Vec::new(),
                                                rows: Vec::new(),
                                                status: err,
                                                is_error: true,
                                            }
                                        } else {
                                            let rows = std::mem::take(&mut *acc_rows.borrow_mut());
                                            let cols = std::mem::take(&mut *acc_cols.borrow_mut());
                                            let status = match outcome.affected_rows {
                                                Some(n) => format!("{n} affected ({:.1} ms)", outcome.exec_ms),
                                                None => format!("{} rows ({:.1} ms)", rows.len(), outcome.exec_ms),
                                            };
                                            NotebookCellOutput {
                                                columns: cols,
                                                rows,
                                                status,
                                                is_error: false,
                                            }
                                        };
                                        let _ = nb_target.update(cx, |nb, cx| {
                                            nb.set_cell_output(cell_id, out, cx);
                                        });
                                    }),
                                    cx,
                                );
                            });
                        });
                    });
                    SqlNotebookPanel::new(Some(on_run), window, cx)
                });
                this.dock_area.update(cx, |area, cx| {
                    area.add_panel_view(
                        panel_handle(panel),
                        DockPlacement::Center,
                        None,
                        window,
                        cx,
                    );
                });
                this.set_notice("Opened SQL Notebook", cx);
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.open_settings_dialog_on(SettingsTab::Appearance, window, cx);
            }))
            .on_action(cx.listener(|this, _: &AiInlinePrompt, window, cx| {
                let ds_opt = this.default_datasource();
                let ddl_preview = ds_opt
                    .as_ref()
                    .zip(this.hooks.catalog_store.as_ref())
                    .and_then(|(ds, cat)| cat.list_objects(ds.id, None, None, 20).ok())
                    .map(|objs| {
                        objs.into_iter()
                            .map(|o| format!("-- {}.{}", o.schema_name, o.name))
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();
                let ai_hook = this.hooks.ai_prompt.clone();
                let ai_cfg = this.ai_settings.read().clone();
                let ai_enabled = ai_hook.is_some() && ai_cfg.enabled;
                let provider_summary = format!("{} ({})", ai_cfg.backend.label(), ai_cfg.model);
                let weak = cx.weak_entity();
                let weak_cfg = cx.weak_entity();
                open_ai_prompt_dialog(
                    ddl_preview,
                    ai_enabled,
                    provider_summary,
                    Rc::new(move |mode, prompt, _, cx| {
                        let Some(hook) = ai_hook.clone() else {
                            return;
                        };
                        let weak = weak.clone();
                        let ds_id = ds_opt.as_ref().map(|d| d.id).unwrap_or_default();
                        cx.defer(move |cx| {
                            let weak_inner = weak.clone();
                            let _ = weak.update(cx, |this, cx| {
                                this.set_notice(format!("Running AI {mode} (schema-only)…"), cx);
                            });
                            hook(
                                ds_id,
                                mode,
                                prompt,
                                Box::new(move |res, cx| {
                                    let _ = weak_inner.update(cx, |this, cx| match res {
                                        Ok(sql) => {
                                            if let Some(con) = this.active_or_last_console() {
                                                con.update(cx, |c, cx| {
                                                    c.set_ghost_suggestion(sql, "AI", cx);
                                                });
                                                this.set_notice(
                                                    "AI suggestion ready (Accept Tab / Word ⌘→ / Dismiss)",
                                                    cx,
                                                );
                                            } else {
                                                this.set_notice("AI returned SQL — open a console (⌘T)", cx);
                                            }
                                        }
                                        Err(err) => {
                                            this.set_notice(format!("AI error: {err}"), cx);
                                        }
                                    });
                                }),
                                cx,
                            );
                        });
                    }),
                    Some(Rc::new(move |window, cx| {
                        let weak_cfg = weak_cfg.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = weak_cfg.update(cx, |this, cx| {
                                this.open_settings_dialog_on(SettingsTab::AiCopilot, window, cx);
                            });
                        });
                    })),
                    window,
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &QuitApp, window, cx| {
                let pending_tx = (this.hooks.uncommitted_tx_count)();
                if pending_tx > 0
                    && let Some(quit_tx) = this.hooks.quit_with_tx.clone()
                {
                    open_quit_confirm_dialog(
                        pending_tx,
                        Rc::new(move |choice, cx| {
                            if choice != QuitChoice::Cancel {
                                quit_tx(choice, cx);
                            }
                        }),
                        window,
                        cx,
                    );
                    return;
                }
                if let Some(store) = &this.store {
                    let _ = store.checkpoint_wal();
                }
                (this.hooks.request_quit)(cx);
            }))
            .child(self.render_title_bar(cx))
            .child(div().flex_1().min_h_0().w_full().child(self.dock_area.clone()))
            .child(self.render_status_bar(cx))
    }
}

fn current_hms() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs();
    let h = (secs / 3600) % 24;
    let m = (secs / 60) % 60;
    let s = secs % 60;
    format!("{h:02}:{m:02}:{s:02}")
}
