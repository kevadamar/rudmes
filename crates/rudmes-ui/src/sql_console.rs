//! Multi-tab SQL Query Console (`P2-01`, `P2-04`, `P2-05`, `P2-08`, `P2-12`,
//! `P2-14`, `P2-15`, `P2-16`) built on `gpui_component`'s Rope `EditorState`
//! with Tree-sitter SQL highlighting, folding, undo/redo, search, and
//! crash-safe 2-second debounced draft persistence.

use crate::actions::{
    CancelQuery, CommitChanges, ExecuteQuery, FormatSql, RollbackChanges, RunScript,
    SHORTCUT_CANCEL, SHORTCUT_COMMIT, SHORTCUT_EXECUTE, ToggleBookmark, ToggleTxMode,
    tooltip_with_shortcut,
};
use crate::settings_dialog::AiSettingsConfig;
use crate::theme::{brutal_ink, brutal_shadow, hex_to_hsla, tabular_nums};
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement, Render, SharedString, Styled,
    Subscription, Task, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::dock::{BasePanel, Panel, PanelEvent};
use gpui_component::highlighter::{Diagnostic, DiagnosticSeverity};
use gpui_component::input::{
    CompletionProvider, Editor, EditorState, Enter as EditorEnter, InputEvent, Position, Rope,
};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use lsp_types::{
    CompletionContext, CompletionItem as LspCompletionItem, CompletionItemKind, CompletionResponse,
    CompletionTextEdit, InlineCompletionContext, InlineCompletionItem, InlineCompletionResponse,
    Range as LspRange, TextEdit,
};
use parking_lot::RwLock;
use rudmes_core::{DataSourceConfig, DataSourceId, DialectId};
use rudmes_sql::CompletionKind;
use rudmes_storage::{CatalogStore, StateStore};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Payload sent to the live inline ghost-text provider (Copilot LSP or BYOK FIM).
#[derive(Debug, Clone)]
pub struct InlineCompletionRequest {
    pub tab_id: String,
    pub data_source_id: DataSourceId,
    pub sql: String,
    pub cursor_offset: usize,
    pub line: u32,
    pub character: u32,
}

/// Async hook bridging `EditorState`'s native inline ghost-text to Copilot LSP / BYOK FIM.
pub type InlineCompletionHook = Arc<
    dyn Fn(InlineCompletionRequest, &mut App) -> Task<anyhow::Result<Option<String>>> + Send + Sync,
>;

/// Native `gpui-component` LSP completion + inline ghost-text provider wired into
/// each SQL Console's `EditorState`.
struct SqlCompletionProvider {
    tab_id: String,
    data_source: Arc<RwLock<Option<DataSourceConfig>>>,
    catalog: Option<CatalogStore>,
    ai_settings: Arc<RwLock<AiSettingsConfig>>,
    inline_hook: Option<InlineCompletionHook>,
}

fn offset_to_line_char(sql: &str, byte_offset: usize) -> (u32, u32) {
    let mut clamped = byte_offset.min(sql.len());
    while clamped > 0 && !sql.is_char_boundary(clamped) {
        clamped -= 1;
    }
    let prefix = &sql[..clamped];
    let line = prefix.as_bytes().iter().filter(|&&b| b == b'\n').count() as u32;
    let col = prefix
        .rsplit('\n')
        .next()
        .map_or(0, |s| s.encode_utf16().count() as u32);
    (line, col)
}

/// Computes the exact LSP UTF-16 replacement range covering the partial SQL
/// identifier right before `byte_offset` so accepting a completion replaces
/// `tr_sales` -> `tr_salesmenu` (never duplicating the typed prefix).
fn word_replace_range(sql: &str, byte_offset: usize) -> LspRange {
    let mut end = byte_offset.min(sql.len());
    while end > 0 && !sql.is_char_boundary(end) {
        end -= 1;
    }
    let before = &sql[..end];
    let word_bytes: usize = before
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .map(char::len_utf8)
        .sum();
    let start = end.saturating_sub(word_bytes);
    let (s_line, s_col) = offset_to_line_char(sql, start);
    let (e_line, e_col) = offset_to_line_char(sql, end);
    LspRange::new(Position::new(s_line, s_col), Position::new(e_line, e_col))
}

impl CompletionProvider for SqlCompletionProvider {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        _trigger: CompletionContext,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<CompletionResponse>> {
        let sql = text.to_string();
        let ds_guard = self.data_source.read().clone();
        let dialect = ds_guard
            .as_ref()
            .map_or(DialectId::GenericSql, |d| d.dialect);
        let ds_id = ds_guard.as_ref().map(|d| d.id);
        let catalog = self.catalog.clone();
        // Run SQLite catalog lookup & ranking off the UI main thread so typing stays 120 FPS.
        cx.background_executor().spawn(async move {
            let items = rudmes_sql::complete_sql(&sql, offset, dialect, catalog.as_ref(), ds_id);
            let replace_range = word_replace_range(&sql, offset);
            let lsp_items: Vec<LspCompletionItem> = items
                .into_iter()
                .take(40)
                .map(|item| {
                    let kind = match item.kind {
                        CompletionKind::Column => CompletionItemKind::FIELD,
                        CompletionKind::Table => CompletionItemKind::CLASS,
                        CompletionKind::View => CompletionItemKind::INTERFACE,
                        CompletionKind::Schema => CompletionItemKind::MODULE,
                        CompletionKind::Function => CompletionItemKind::FUNCTION,
                        CompletionKind::JoinCondition | CompletionKind::Template => {
                            CompletionItemKind::SNIPPET
                        }
                        CompletionKind::Keyword => CompletionItemKind::KEYWORD,
                    };
                    let sort_rank = 1000u32.saturating_sub(item.score);
                    LspCompletionItem {
                        label: item.label.clone(),
                        kind: Some(kind),
                        detail: Some(item.detail),
                        text_edit: Some(CompletionTextEdit::Edit(TextEdit::new(
                            replace_range,
                            item.insert_text,
                        ))),
                        sort_text: Some(format!("{sort_rank:04}_{}", item.label)),
                        ..Default::default()
                    }
                })
                .collect();
            Ok(CompletionResponse::Array(lsp_items))
        })
    }

    fn inline_completion(
        &self,
        rope: &Rope,
        offset: usize,
        _trigger: InlineCompletionContext,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<InlineCompletionResponse>> {
        let ai_cfg = self.ai_settings.read().clone();
        if !ai_cfg.enabled || !ai_cfg.inline_ghost_text {
            return Task::ready(Ok(InlineCompletionResponse::Array(Vec::new())));
        }
        let Some(hook) = self.inline_hook.clone() else {
            return Task::ready(Ok(InlineCompletionResponse::Array(Vec::new())));
        };
        let sql = rope.to_string();
        if sql.trim().len() < 4 {
            return Task::ready(Ok(InlineCompletionResponse::Array(Vec::new())));
        }
        let (line, character) = offset_to_line_char(&sql, offset);
        let data_source_id = self
            .data_source
            .read()
            .as_ref()
            .map(|d| d.id)
            .unwrap_or_default();
        let req = InlineCompletionRequest {
            tab_id: self.tab_id.clone(),
            data_source_id,
            sql,
            cursor_offset: offset,
            line,
            character,
        };
        let task = hook(req, cx);
        cx.spawn(async move |_| match task.await {
            Ok(Some(text)) if !text.trim().is_empty() => Ok(InlineCompletionResponse::Array(vec![
                InlineCompletionItem {
                    insert_text: text,
                    filter_text: None,
                    range: None,
                    command: None,
                    insert_text_format: None,
                },
            ])),
            _ => Ok(InlineCompletionResponse::Array(Vec::new())),
        })
    }

    fn inline_completion_debounce(&self) -> Duration {
        Duration::from_millis(250)
    }

    fn is_completion_trigger(&self, _offset: usize, new_text: &str, _cx: &mut App) -> bool {
        new_text == "."
            || (new_text.len() == 1
                && new_text
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_'))
    }
}

/// Callback invoked when the user runs SQL from a console tab.
pub type RunSqlCb =
    Rc<dyn Fn(String, String, Option<DataSourceConfig>, bool, &mut Window, &mut App)>;
pub type CancelDsCb = Rc<dyn Fn(DataSourceId, &mut App)>;
pub type TxActionCb = Rc<dyn Fn(DataSourceConfig, &mut App)>;
pub type BookmarkLineCb = Rc<dyn Fn(String, Option<DataSourceId>, u32, &mut App)>;
pub type CycleDsCb = Rc<dyn Fn(Option<DataSourceId>) -> Option<DataSourceConfig>>;
pub type ListDsCb = Rc<dyn Fn() -> Vec<DataSourceConfig>>;
pub type ExplainSqlCb = Rc<dyn Fn(String, Option<DataSourceConfig>, bool, &mut Window, &mut App)>;
pub type AnalyzeSqlCb = Rc<dyn Fn(String, String, Option<DataSourceConfig>, &mut App)>;
pub type ConsolePopupCb =
    Rc<dyn Fn(String, String, usize, Option<DataSourceConfig>, &mut Window, &mut App)>;
pub type GhostRequestCb = Rc<dyn Fn(String, String, usize, Option<DataSourceConfig>, &mut App)>;

/// Callbacks wired by [`crate::WorkspaceShell`] into each SQL console tab.
#[derive(Clone, Default)]
pub struct ConsoleCallbacks {
    pub on_run_sql: Option<RunSqlCb>,
    pub on_cancel: Option<CancelDsCb>,
    pub on_force_cancel: Option<CancelDsCb>,
    pub on_begin_tx: Option<TxActionCb>,
    pub on_commit: Option<TxActionCb>,
    pub on_rollback: Option<TxActionCb>,
    pub on_bookmark: Option<BookmarkLineCb>,
    pub on_cycle_ds: Option<CycleDsCb>,
    pub on_list_ds: Option<ListDsCb>,
    pub on_explain: Option<ExplainSqlCb>,
    pub on_analyze: Option<AnalyzeSqlCb>,
    pub on_complete: Option<ConsolePopupCb>,
    pub on_intentions: Option<ConsolePopupCb>,
    pub on_templates: Option<ConsolePopupCb>,
    pub on_ghost_request: Option<GhostRequestCb>,
}

impl std::fmt::Debug for ConsoleCallbacks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConsoleCallbacks").finish_non_exhaustive()
    }
}

/// Dockable SQL editor tab backed by a Rope buffer and Tree-sitter SQL highlighter.
pub struct SqlConsolePanel {
    tab_id: String,
    title: SharedString,
    editor: Entity<EditorState>,
    data_source: Option<DataSourceConfig>,
    ds_shared: Arc<RwLock<Option<DataSourceConfig>>>,
    active_schema: Option<String>,
    file_path: Option<String>,
    auto_commit: bool,
    in_transaction: bool,
    running: bool,
    running_started: Option<Instant>,
    running_timeout_secs: u64,
    running_stmt: Option<(usize, usize)>,
    cancelling: bool,
    timeout_override_secs: Option<u64>,
    running_timer_task: Option<Task<()>>,
    param_cache: HashMap<String, String>,
    use_parameters: bool,
    ghost: crate::ai_overlay::GhostTextState,
    state_store: Option<StateStore>,
    catalog_store: Option<CatalogStore>,
    save_gen: Arc<AtomicU64>,
    analyze_gen: Arc<AtomicU64>,
    toolbar_gen: Arc<AtomicU64>,
    cached_run_label: SharedString,
    cached_run_tooltip: SharedString,
    cached_script_label: SharedString,
    callbacks: ConsoleCallbacks,
    last_editor_sig: (std::ops::Range<usize>, usize, usize),
    _sub: Subscription,
    _obs: Subscription,
}

impl std::fmt::Debug for SqlConsolePanel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlConsolePanel")
            .field("tab_id", &self.tab_id)
            .field("title", &self.title)
            .field("auto_commit", &self.auto_commit)
            .field("in_transaction", &self.in_transaction)
            .finish_non_exhaustive()
    }
}

impl SqlConsolePanel {
    /// Creates a new SQL console tab with optional initial text, bound data source,
    /// and native caret-anchored schema autocomplete + inline ghost-text provider.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        tab_id: String,
        title: String,
        initial_sql: String,
        data_source: Option<DataSourceConfig>,
        file_path: Option<String>,
        state_store: Option<StateStore>,
        catalog_store: Option<CatalogStore>,
        ai_settings: Arc<RwLock<AiSettingsConfig>>,
        inline_completion: Option<InlineCompletionHook>,
        callbacks: ConsoleCallbacks,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let ds_shared = Arc::new(RwLock::new(data_source.clone()));
        let provider = Rc::new(SqlCompletionProvider {
            tab_id: tab_id.clone(),
            data_source: ds_shared.clone(),
            catalog: catalog_store.clone(),
            ai_settings,
            inline_hook: inline_completion,
        });
        let editor = cx.new(|cx| {
            let mut st = EditorState::new(window, cx)
                .language("sql")
                .line_number(true)
                .searchable(true)
                .default_value(initial_sql);
            st.lsp_mut().completion_provider = Some(provider);
            st
        });

        let save_gen = Arc::new(AtomicU64::new(0));
        let analyze_gen = Arc::new(AtomicU64::new(0));
        let toolbar_gen = Arc::new(AtomicU64::new(0));
        let sub = cx.subscribe_in(
            &editor,
            window,
            |this, _ed, event: &InputEvent, window, cx| {
                match event {
                    InputEvent::Change => {
                        // Zero synchronous full-buffer clones, SQL parsing, or SQLite calls on
                        // keystroke: both draft save (2s) and AST analysis (350ms) are debounced.
                        this.schedule_draft_save_debounced(cx);
                        this.schedule_analyze_debounced(cx);
                    }
                    InputEvent::PressEnter {
                        secondary: true,
                        shift,
                    } => {
                        // `gpui-component`'s Input consumes `cmd-enter` / `ctrl-enter` in its own
                        // key context; defer outside `InputBaseState::enter`'s mutable borrow to
                        // guarantee zero GPUI re-entrancy panics.
                        // `Cmd+Shift+Enter` / `Ctrl+Shift+Enter` triggers DataGrip-style formatting
                        // (formatting only the active selection when highlighted).
                        let do_format = *shift;
                        let weak = cx.weak_entity();
                        window.defer(cx, move |window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                if do_format {
                                    this.format_buffer(window, cx);
                                } else {
                                    this.trigger_run(false, window, cx);
                                }
                            });
                        });
                    }
                    _ => {}
                }
            },
        );

        let init_sig = {
            let ed_r = editor.read(cx);
            (ed_r.selected_range(), ed_r.cursor(), ed_r.text().len())
        };
        let obs = cx.observe(&editor, |this, ed, cx| {
            let ed_r = ed.read(cx);
            let sel = ed_r.selected_range();
            let sig = (sel.clone(), ed_r.cursor(), ed_r.text().len());
            if sig == this.last_editor_sig {
                return;
            }
            let selection_toggled = sel.is_empty() != this.last_editor_sig.0.is_empty();
            this.last_editor_sig = sig;
            if selection_toggled {
                // Instant feedback when highlighting or clearing a SQL selection.
                this.recompute_toolbar_labels(cx);
            } else {
                // Debounced update during typing/cursor navigation so `render` stays idle.
                this.schedule_toolbar_labels_debounced(cx);
            }
        });

        let auto_commit = data_source.as_ref().is_none_or(|d| d.auto_commit);
        let active_schema = data_source.as_ref().map(|d| match d.dialect {
            DialectId::Sqlite => "main".to_string(),
            DialectId::MySql | DialectId::MariaDb => {
                d.database.clone().unwrap_or_else(|| "default".to_string())
            }
            _ => "public".to_string(),
        });
        let init_dialect = data_source
            .as_ref()
            .map_or(DialectId::GenericSql, |d| d.dialect);
        let (init_run_lbl, init_run_tip, init_script_lbl) =
            compute_toolbar_labels(editor.read(cx), init_dialect);

        Self {
            tab_id,
            title: SharedString::from(title),
            editor,
            data_source,
            ds_shared,
            active_schema,
            file_path,
            auto_commit,
            in_transaction: false,
            running: false,
            running_started: None,
            running_timeout_secs: 60,
            running_stmt: None,
            cancelling: false,
            timeout_override_secs: None,
            running_timer_task: None,
            param_cache: HashMap::new(),
            use_parameters: true,
            ghost: crate::ai_overlay::GhostTextState::default(),
            state_store,
            catalog_store,
            save_gen,
            analyze_gen,
            toolbar_gen,
            cached_run_label: SharedString::from(init_run_lbl),
            cached_run_tooltip: SharedString::from(init_run_tip),
            cached_script_label: SharedString::from(init_script_lbl),
            callbacks,
            last_editor_sig: init_sig,
            _sub: sub,
            _obs: obs,
        }
    }

    #[must_use]
    pub fn tab_id(&self) -> &str {
        &self.tab_id
    }

    #[must_use]
    pub fn data_source(&self) -> Option<&DataSourceConfig> {
        self.data_source.as_ref()
    }

    #[must_use]
    pub fn file_path(&self) -> Option<&str> {
        self.file_path.as_deref()
    }

    #[must_use]
    pub fn param_cache(&self) -> &HashMap<String, String> {
        &self.param_cache
    }

    pub fn update_param_cache(&mut self, values: HashMap<String, String>) {
        self.param_cache.extend(values);
    }

    #[must_use]
    pub const fn use_parameters(&self) -> bool {
        self.use_parameters
    }

    #[must_use]
    pub const fn auto_commit(&self) -> bool {
        self.auto_commit
    }

    #[must_use]
    pub const fn in_transaction(&self) -> bool {
        self.in_transaction
    }

    pub fn set_running(&mut self, running: bool, cx: &mut Context<Self>) {
        let timeout_secs = self.effective_timeout_secs();
        self.set_running_with_meta(running, timeout_secs, None, cx);
    }

    /// Updates running state together with live elapsed timer, threshold, and multi-statement
    /// progress (`1/5`). Spawns a lightweight 200ms UI ticker ONLY while running (`0%` idle CPU).
    pub fn set_running_with_meta(
        &mut self,
        running: bool,
        timeout_secs: u64,
        stmt_progress: Option<(usize, usize)>,
        cx: &mut Context<Self>,
    ) {
        self.running = running;
        self.running_timeout_secs = timeout_secs;
        self.running_stmt = stmt_progress;
        if running {
            if self.running_started.is_none() {
                self.running_started = Some(Instant::now());
            }
            self.cancelling = false;
            if self.running_timer_task.is_none() {
                self.running_timer_task = Some(cx.spawn(async move |weak, cx| {
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_millis(200))
                            .await;
                        let keep_going = weak
                            .update(cx, |this, cx| {
                                if this.running {
                                    cx.notify();
                                    true
                                } else {
                                    false
                                }
                            })
                            .unwrap_or(false);
                        if !keep_going {
                            break;
                        }
                    }
                }));
            }
        } else {
            self.running_started = None;
            self.running_stmt = None;
            self.cancelling = false;
            self.running_timer_task = None;
        }
        cx.notify();
    }

    /// Marks the currently running query as cancelling so the Stop button escalates to
    /// `Force Stop` if the database server takes too long to respond to soft cancel.
    pub fn mark_cancelling(&mut self, cx: &mut Context<Self>) {
        if self.running {
            self.cancelling = true;
            cx.notify();
        }
    }

    /// Returns the effective query auto-stop threshold (seconds; `0` = Off) for this console tab.
    #[must_use]
    pub fn effective_timeout_secs(&self) -> u64 {
        if let Some(ov) = self.timeout_override_secs {
            return ov;
        }
        self.data_source
            .as_ref()
            .map_or(rudmes_core::DEFAULT_QUERY_TIMEOUT_SECS, |ds| {
                ds.effective_query_timeout_secs()
            })
    }

    /// Sets a per-tab auto-stop threshold override (`None` = use Data Source default).
    pub fn set_timeout_override(&mut self, secs: Option<u64>, cx: &mut Context<Self>) {
        self.timeout_override_secs = secs;
        cx.notify();
    }

    pub fn set_in_transaction(&mut self, in_tx: bool, cx: &mut Context<Self>) {
        self.in_transaction = in_tx;
        cx.notify();
    }

    pub fn set_data_source(&mut self, ds: Option<DataSourceConfig>, cx: &mut Context<Self>) {
        self.auto_commit = ds.as_ref().is_none_or(|d| d.auto_commit);
        self.active_schema = ds.as_ref().map(|d| match d.dialect {
            DialectId::Sqlite => "main".to_string(),
            DialectId::MySql | DialectId::MariaDb => {
                d.database.clone().unwrap_or_else(|| "default".to_string())
            }
            _ => "public".to_string(),
        });
        *self.ds_shared.write() = ds.clone();
        self.data_source = ds;
        self.recompute_toolbar_labels(cx);
        cx.notify();
    }

    /// Switches the displayed active schema / database badge for this console tab.
    pub fn set_active_schema(&mut self, schema: String, cx: &mut Context<Self>) {
        self.active_schema = Some(schema);
        cx.notify();
    }

    /// Replaces the entire editor text (e.g. paste from Query History or DDL).
    pub fn set_sql_text(&mut self, sql: String, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |ed, cx| {
            ed.set_value(sql.clone(), window, cx);
        });
        self.schedule_draft_save(sql, cx);
        cx.notify();
    }

    /// Formats the selected SQL in-place if a non-empty selection is active, otherwise formats
    /// the entire buffer (`Cmd+Shift+Enter` / `Ctrl+Shift+Enter` / `Cmd+Alt+L`, `P4-11`).
    /// Returns `true` when only the active selection was formatted.
    pub fn format_buffer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let selected = self.editor.read(cx).selected_text().to_string();
        if !selected.trim().is_empty() {
            let lead_len = selected.len() - selected.trim_start().len();
            let trail_start = selected.trim_end().len();
            let core = selected.trim();
            let formatted_core =
                rudmes_sql::format_sql(core, &rudmes_sql::FormatOptions::default());
            let replacement = format!(
                "{}{formatted_core}{}",
                &selected[..lead_len],
                &selected[trail_start..]
            );
            self.editor.update(cx, |ed, cx| {
                ed.replace(replacement, window, cx);
            });
            let full = self.editor.read(cx).value().to_string();
            self.schedule_draft_save(full, cx);
            cx.notify();
            return true;
        }
        let raw = self.editor.read(cx).value().to_string();
        if raw.trim().is_empty() {
            return false;
        }
        let formatted = rudmes_sql::format_sql(&raw, &rudmes_sql::FormatOptions::default());
        self.set_sql_text(formatted, window, cx);
        false
    }

    /// Returns the caret byte offset inside the active Rope buffer.
    #[must_use]
    pub fn cursor_offset(&self, cx: &App) -> usize {
        self.editor.read(cx).cursor()
    }

    /// Returns the full SQL text currently in the editor buffer.
    #[must_use]
    pub fn sql_text(&self, cx: &App) -> String {
        self.editor.read(cx).value().to_string()
    }

    /// Displays an inline opt-in AI ghost-text completion suggestion (`P4-16`).
    pub fn set_ghost_suggestion(
        &mut self,
        text: impl Into<String>,
        provider: &'static str,
        cx: &mut Context<Self>,
    ) {
        self.ghost.show(text, provider);
        cx.notify();
    }

    /// Inserts a snippet at the active caret position (preserving Undo/Redo).
    pub fn append_snippet(&mut self, snippet: String, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |ed, cx| {
            ed.insert(snippet, window, cx);
        });
        let full = self.editor.read(cx).value().to_string();
        self.schedule_draft_save(full, cx);
        cx.notify();
    }

    /// Moves the caret to a 1-indexed `(line, column)` and optionally attaches a diagnostic underline.
    pub fn jump_to_error(
        &mut self,
        line: u32,
        column: u32,
        message: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let zero_line = line.saturating_sub(1);
        let zero_col = column.saturating_sub(1);
        let pos = Position::new(zero_line, zero_col);
        self.editor.update(cx, |ed, cx| {
            ed.set_cursor_position(pos, window, cx);
            if let Some(msg) = message
                && let Some(diags) = ed.diagnostics_mut()
            {
                diags.clear();
                let end_pos = Position::new(zero_line, zero_col.saturating_add(8));
                diags.push(
                    Diagnostic::new(pos..end_pos, msg).with_severity(DiagnosticSeverity::Error),
                );
            }
            ed.focus_handle(cx).focus(window, cx);
        });
        cx.notify();
    }

    /// Clears inline error diagnostics before a fresh run.
    pub fn clear_diagnostics(&mut self, cx: &mut Context<Self>) {
        self.editor.update(cx, |ed, _| {
            if let Some(diags) = ed.diagnostics_mut() {
                diags.clear();
            }
        });
    }

    /// Returns the selected text if non-empty, otherwise the full script or statement at caret.
    pub fn extract_sql_to_run(&self, entire_script: bool, cx: &App) -> String {
        let ed = self.editor.read(cx);
        let full = ed.value().to_string();
        if entire_script {
            return full;
        }
        let selected = ed.selected_text().to_string();
        if !selected.trim().is_empty() {
            return selected;
        }
        let dialect = self
            .data_source
            .as_ref()
            .map_or(DialectId::GenericSql, |d| d.dialect);
        let cursor = ed.cursor();
        rudmes_sql::statement_at_offset(&full, cursor, dialect)
            .map(|s| s.sql)
            .unwrap_or(full)
    }

    /// Returns the 1-indexed line number of the caret.
    #[must_use]
    pub fn current_line(&self, cx: &App) -> u32 {
        let ed = self.editor.read(cx);
        let cursor = ed.cursor();
        let text = ed.value();
        let end = cursor.min(text.len());
        text.as_bytes()[..end]
            .iter()
            .filter(|&&b| b == b'\n')
            .count() as u32
            + 1
    }

    fn schedule_draft_save_debounced(&self, cx: &mut Context<Self>) {
        let Some(store) = self.state_store.clone() else {
            return;
        };
        let generation = self.save_gen.fetch_add(1, Ordering::Relaxed) + 1;
        let gen_check = self.save_gen.clone();
        let tab_id = self.tab_id.clone();
        let title = self.title.to_string();
        let ds_id = self.data_source.as_ref().map(|d| d.id.to_string());

        cx.spawn(async move |weak, cx| {
            // 2-second debounce for crash-safe continuous draft persistence (P2-16).
            cx.background_executor().timer(Duration::from_secs(2)).await;
            if gen_check.load(Ordering::Relaxed) != generation {
                return;
            }
            let content = weak
                .read_with(cx, |this, cx| this.editor.read(cx).value().to_string())
                .ok();
            let Some(content) = content else {
                return;
            };
            cx.background_executor()
                .spawn(async move {
                    if let Err(err) = store.save_draft(&tab_id, &title, &content, ds_id.as_deref())
                    {
                        tracing::warn!(error = %err, "draft auto-save failed");
                    }
                })
                .await;
        })
        .detach();
    }

    fn schedule_analyze_debounced(&self, cx: &mut Context<Self>) {
        if self.callbacks.on_analyze.is_none() {
            return;
        }
        let generation = self.analyze_gen.fetch_add(1, Ordering::Relaxed) + 1;
        let gen_check = self.analyze_gen.clone();

        cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(350))
                .await;
            if gen_check.load(Ordering::Relaxed) != generation {
                return;
            }
            let _ = weak.update(cx, |this, cx| {
                if let Some(cb) = &this.callbacks.on_analyze {
                    let text = this.editor.read(cx).value().to_string();
                    cb(this.tab_id.clone(), text, this.data_source.clone(), cx);
                }
            });
        })
        .detach();
    }

    fn schedule_toolbar_labels_debounced(&self, cx: &mut Context<Self>) {
        let generation = self.toolbar_gen.fetch_add(1, Ordering::Relaxed) + 1;
        let gen_check = self.toolbar_gen.clone();

        cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(120))
                .await;
            if gen_check.load(Ordering::Relaxed) != generation {
                return;
            }
            let _ = weak.update(cx, |this, cx| {
                this.recompute_toolbar_labels(cx);
            });
        })
        .detach();
    }

    fn recompute_toolbar_labels(&mut self, cx: &mut Context<Self>) {
        let dialect = self
            .data_source
            .as_ref()
            .map_or(DialectId::GenericSql, |d| d.dialect);
        let (run_lbl, run_tip, script_lbl) = compute_toolbar_labels(self.editor.read(cx), dialect);
        let next_run = SharedString::from(run_lbl);
        let next_tip = SharedString::from(run_tip);
        let next_script = SharedString::from(script_lbl);
        if next_run != self.cached_run_label
            || next_tip != self.cached_run_tooltip
            || next_script != self.cached_script_label
        {
            self.cached_run_label = next_run;
            self.cached_run_tooltip = next_tip;
            self.cached_script_label = next_script;
            cx.notify();
        }
    }

    fn schedule_draft_save(&self, content: String, cx: &mut Context<Self>) {
        let Some(store) = self.state_store.clone() else {
            return;
        };
        let generation = self.save_gen.fetch_add(1, Ordering::Relaxed) + 1;
        let gen_check = self.save_gen.clone();
        let tab_id = self.tab_id.clone();
        let title = self.title.to_string();
        let ds_id = self.data_source.as_ref().map(|d| d.id.to_string());

        cx.spawn(async move |_, cx| {
            // 2-second debounce for crash-safe continuous draft persistence (P2-16).
            cx.background_executor().timer(Duration::from_secs(2)).await;
            if gen_check.load(Ordering::Relaxed) != generation {
                return;
            }
            cx.background_executor()
                .spawn(async move {
                    if let Err(err) = store.save_draft(&tab_id, &title, &content, ds_id.as_deref())
                    {
                        tracing::warn!(error = %err, "draft auto-save failed");
                    }
                })
                .await;
        })
        .detach();
    }

    /// Runs selected SQL, statement at caret (with DataGrip-style subquery chooser when
    /// caret sits inside a subquery/CTE), or the entire script (`⌘⇧↩`).
    pub fn trigger_run(
        &mut self,
        entire_script: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear_diagnostics(cx);
        let (full, selected, cursor) = {
            let ed = self.editor.read(cx);
            (
                ed.value().to_string(),
                ed.selected_text().to_string(),
                ed.cursor(),
            )
        };
        if entire_script {
            if !full.trim().is_empty() {
                self.dispatch_sql_payload(full, true, window, cx);
            }
            return;
        }
        if !selected.trim().is_empty() {
            // Execute ONLY the selected SQL (supports single subquery OR multiple statements).
            self.dispatch_sql_payload(selected, false, window, cx);
            return;
        }

        let dialect = self
            .data_source
            .as_ref()
            .map_or(DialectId::GenericSql, |d| d.dialect);
        let candidates = rudmes_sql::execution_candidates_at_offset(&full, cursor, dialect);
        if candidates.len() > 1 {
            self.open_choose_statement_dialog(candidates, window, cx);
            return;
        }
        let sql = candidates.into_iter().next().map(|c| c.sql).unwrap_or(full);
        if !sql.trim().is_empty() {
            self.dispatch_sql_payload(sql, false, window, cx);
        }
    }

    fn dispatch_sql_payload(
        &self,
        sql: String,
        entire_script: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if sql.trim().is_empty() {
            return;
        }
        if let Some(cb) = self.callbacks.on_run_sql.clone() {
            let tab_id = self.tab_id.clone();
            let mut ds = self.data_source.clone();
            if let (Some(ds_cfg), Some(ov)) = (&mut ds, self.timeout_override_secs) {
                ds_cfg.query_timeout_secs = Some(ov);
            }
            cb(tab_id, sql, ds, entire_script, window, cx);
        }
    }

    fn open_choose_statement_dialog(
        &self,
        candidates: Vec<rudmes_sql::ExecutionCandidate>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let on_run = self.callbacks.on_run_sql.clone();
        let tab_id = self.tab_id.clone();
        let ds = self.data_source.clone();

        window.open_dialog(cx, move |dialog, _window, cx| {
            let theme = cx.theme().clone();
            let is_dark = theme.mode.is_dark();
            let ink = brutal_ink(is_dark);
            let mono = theme.mono_font_family.clone();

            dialog
                .title("Choose Statement to Execute (⌘↩)")
                .width(px(580.0))
                .child(
                    v_flex()
                        .gap_2()
                        .child(
                            div().text_xs().text_color(theme.muted_foreground).child(
                                "Caret is inside a subquery/CTE — pick which SQL scope to run:",
                            ),
                        )
                        .children(candidates.iter().enumerate().map(|(ix, cand)| {
                            let cb = on_run.clone();
                            let tid = tab_id.clone();
                            let ds_c = ds.clone();
                            let sql_to_run = cand.sql.clone();
                            let preview_one_line: String =
                                cand.sql.split_whitespace().collect::<Vec<_>>().join(" ");
                            let preview_trimmed = if preview_one_line.len() > 86 {
                                let mut cut = 86;
                                while cut > 0 && !preview_one_line.is_char_boundary(cut) {
                                    cut -= 1;
                                }
                                format!("{}…", &preview_one_line[..cut])
                            } else {
                                preview_one_line
                            };

                            h_flex()
                                .p_2()
                                .gap_2()
                                .rounded(px(4.0))
                                .border_1()
                                .border_color(ink)
                                .bg(theme.sidebar)
                                .items_center()
                                .justify_between()
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(gpui::FontWeight::BOLD)
                                                .text_color(theme.foreground)
                                                .child(cand.label.clone()),
                                        )
                                        .child(
                                            div()
                                                .font_family(mono.clone())
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .truncate()
                                                .child(preview_trimmed),
                                        ),
                                )
                                .child(
                                    Button::new(SharedString::from(format!("choose-stmt-{ix}")))
                                        .when(ix == 0, |b| {
                                            b.primary()
                                                .border_2()
                                                .border_color(ink)
                                                .shadow(brutal_shadow(is_dark, 2.0))
                                        })
                                        .when(ix > 0, |b| b.outline().border_1().border_color(ink))
                                        .xsmall()
                                        .icon(Icon::empty().path("icons/play.svg"))
                                        .label("Run")
                                        .on_click(move |_, window, cx| {
                                            window.close_dialog(cx);
                                            if let Some(cb) = &cb {
                                                let cb = cb.clone();
                                                let tid = tid.clone();
                                                let sql = sql_to_run.clone();
                                                let ds_c = ds_c.clone();
                                                window.defer(cx, move |window, cx| {
                                                    cb(tid, sql, ds_c, false, window, cx);
                                                });
                                            }
                                        }),
                                )
                        })),
                )
                .footer(
                    h_flex().w_full().justify_end().child(
                        Button::new("choose-stmt-cancel")
                            .ghost()
                            .xsmall()
                            .label("Cancel")
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    ),
                )
        });
    }

    fn toggle_tx_mode(&mut self, cx: &mut Context<Self>) {
        self.auto_commit = !self.auto_commit;
        if !self.auto_commit
            && let Some(ds) = self.data_source.clone()
            && let Some(cb) = &self.callbacks.on_begin_tx
        {
            cb(ds, cx);
        }
        cx.notify();
    }
}

impl EventEmitter<PanelEvent> for SqlConsolePanel {}

impl Focusable for SqlConsolePanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.read(cx).focus_handle(cx)
    }
}

impl BasePanel for SqlConsolePanel {
    fn panel_name(&self) -> &'static str {
        "sql_console"
    }

    fn closable(&self, _cx: &App) -> bool {
        true
    }

    fn on_removed(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        if let Some(store) = &self.state_store {
            let _ = store.delete_draft(&self.tab_id);
        }
    }
}

impl Panel for SqlConsolePanel {
    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        if self.in_transaction {
            SharedString::from(format!("● {}", self.title))
        } else {
            self.title.clone()
        }
    }

    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(self.title.clone())
    }

    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }
}

impl Render for SqlConsolePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let is_dark = theme.mode.is_dark();

        let (ds_label, env_stripe) = match &self.data_source {
            Some(ds) => {
                let fg = hex_to_hsla(if is_dark {
                    ds.env_tag.dark_fg_hex()
                } else {
                    ds.env_tag.light_fg_hex()
                });
                let bg = hex_to_hsla(if is_dark {
                    ds.env_tag.dark_bg_hex()
                } else {
                    ds.env_tag.light_bg_hex()
                });
                (
                    format!(
                        "{} • {}",
                        ds.name,
                        self.active_schema.as_deref().unwrap_or("")
                    ),
                    Some((fg, bg, ds.env_tag.label().to_string(), ds.read_only)),
                )
            }
            None => ("No Data Source".to_string(), None),
        };

        let on_list_ds = self.callbacks.on_list_ds.clone();
        let on_cycle = self.callbacks.on_cycle_ds.clone();
        let cur_ds_id = self.data_source.as_ref().map(|d| d.id);
        let cur_schema = self.active_schema.clone();
        let cat_for_menu = self.catalog_store.clone();
        let weak_console = cx.weak_entity();
        let on_cancel = self.callbacks.on_cancel.clone();
        let on_force_cancel = self.callbacks.on_force_cancel.clone();
        let on_commit = self.callbacks.on_commit.clone();
        let on_rollback = self.callbacks.on_rollback.clone();
        let ds_for_tx = self.data_source.clone();
        let on_bm = self.callbacks.on_bookmark.clone();

        let elapsed_secs = self
            .running_started
            .map_or(0.0, |t| t.elapsed().as_secs_f64());
        let active_timeout = self.running_timeout_secs;
        let near_timeout =
            self.running && active_timeout > 0 && elapsed_secs >= (active_timeout as f64) * 0.75;
        let eff_timeout = self.effective_timeout_secs();
        let timeout_pill_label = if eff_timeout == 0 {
            "Timeout: Off ▾".to_string()
        } else if self.timeout_override_secs.is_some() {
            format!("Timeout: {eff_timeout}s ▾")
        } else {
            format!("Auto: {eff_timeout}s ▾")
        };

        // Zero-allocation read of debounced Run / Script toolbar labels (never parses SQL in render!).
        let run_label = if self.running {
            let stmt_prefix = self
                .running_stmt
                .filter(|&(_, total)| total > 1)
                .map(|(cur, total)| format!("{cur}/{total} • "))
                .unwrap_or_default();
            if self.cancelling {
                SharedString::from(format!("Cancelling… {elapsed_secs:.1}s"))
            } else if active_timeout > 0 {
                SharedString::from(format!(
                    "{stmt_prefix}Running {elapsed_secs:.1}s / {active_timeout}s"
                ))
            } else {
                SharedString::from(format!("{stmt_prefix}Running {elapsed_secs:.1}s"))
            }
        } else {
            self.cached_run_label.clone()
        };
        let run_tooltip = if self.running {
            SharedString::from(if active_timeout > 0 {
                format!(
                    "Query running ({elapsed_secs:.1}s) — auto-stops at {active_timeout}s (press ⌘F2 to stop early)"
                )
            } else {
                format!("Query running ({elapsed_secs:.1}s) — press ⌘F2 to stop")
            })
        } else {
            self.cached_run_tooltip.clone()
        };
        let script_label = self.cached_script_label.clone();

        v_flex()
            .id(SharedString::from(format!("console-{}", self.tab_id)))
            .key_context("SqlConsole")
            .size_full()
            .bg(theme.background)
            .capture_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                let ks = &event.keystroke;
                // `Cmd+Shift+Enter` / `Ctrl+Shift+Enter` → DataGrip-style format selection (or buffer),
                // intercepted before `Input`'s `shift-enter` binding can insert a newline.
                if ks.key == "enter"
                    && ks.modifiers.shift
                    && (ks.modifiers.platform || ks.modifiers.control)
                    && !ks.modifiers.alt
                {
                    cx.stop_propagation();
                    let weak = cx.weak_entity();
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.format_buffer(window, cx);
                        });
                    });
                    return;
                }
                if ks.key == "tab"
                    && !ks.modifiers.shift
                    && !ks.modifiers.control
                    && !ks.modifiers.platform
                    && !ks.modifiers.alt
                    && this.editor.read(cx).completion_menu_state().open
                {
                    cx.stop_propagation();
                    window.dispatch_action(
                        Box::new(EditorEnter {
                            secondary: false,
                            shift: false,
                        }),
                        cx,
                    );
                }
            }))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if this.ghost.suggestion.is_none() {
                    return;
                }
                let ks = &event.keystroke;
                if ks.key == "escape" {
                    this.ghost.dismiss();
                    cx.notify();
                } else if ks.key == "tab"
                    && !ks.modifiers.shift
                    && let Some(text) = this.ghost.accept_all()
                {
                    this.append_snippet(text, window, cx);
                } else if ks.key == "right"
                    && ks.modifiers.platform
                    && let Some(word) = this.ghost.accept_next_word()
                {
                    this.append_snippet(word, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ExecuteQuery, window, cx| {
                this.trigger_run(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &RunScript, window, cx| {
                this.trigger_run(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CancelQuery, _, cx| {
                if let (Some(ds), Some(cb)) = (&this.data_source, &this.callbacks.on_cancel) {
                    cb(ds.id, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CommitChanges, _, cx| {
                if let (Some(ds), Some(cb)) = (&this.data_source, &this.callbacks.on_commit) {
                    cb(ds.clone(), cx);
                }
            }))
            .on_action(cx.listener(|this, _: &RollbackChanges, _, cx| {
                if let (Some(ds), Some(cb)) = (&this.data_source, &this.callbacks.on_rollback) {
                    cb(ds.clone(), cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleTxMode, _, cx| {
                this.toggle_tx_mode(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleBookmark, _, cx| {
                let line = this.current_line(cx);
                let title = this.title.to_string();
                let ds_id = this.data_source.as_ref().map(|d| d.id);
                if let Some(cb) = &this.callbacks.on_bookmark {
                    cb(title, ds_id, line, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FormatSql, window, cx| {
                this.format_buffer(window, cx);
            }))
            .when_some(env_stripe.clone(), |this, (fg, bg, label, ro)| {
                this.child(
                    h_flex()
                        .w_full()
                        .px_2p5()
                        .py_0p5()
                        .bg(bg)
                        .gap_2()
                        .items_center()
                        .text_size(px(10.5))
                        .text_color(fg)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(label)
                        .when(ro, |r| r.child("• READ-ONLY")),
                )
            })
            .child(
                h_flex()
                    .px_2p5()
                    .py_1p5()
                    .gap_1p5()
                    .border_b_2()
                    .border_color(brutal_ink(is_dark))
                    .bg(theme.tab_bar)
                    .items_center()
                    .child(
                        Button::new(SharedString::from(format!("con-run-{}", self.tab_id)))
                            .primary()
                            .xsmall()
                            .border_2()
                            .border_color(brutal_ink(is_dark))
                            .shadow(brutal_shadow(is_dark, 2.0))
                            .icon(Icon::empty().path("icons/play.svg"))
                            .label(run_label)
                            .tooltip(run_tooltip)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.trigger_run(false, window, cx);
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("con-script-{}", self.tab_id)))
                            .outline()
                            .xsmall()
                            .border_1()
                            .border_color(brutal_ink(is_dark))
                            .label(script_label)
                            .tooltip("Execute entire SQL script sequentially (⌘⌥↩)")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.trigger_run(true, window, cx);
                            })),
                    )
                    .when(self.running, |this| {
                        let is_cancelling = self.cancelling;
                        let on_force = on_force_cancel.clone();
                        this.when(near_timeout && !is_cancelling, |row| {
                            row.child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded(px(3.0))
                                    .border_1()
                                    .border_color(theme.warning)
                                    .text_size(px(10.0))
                                    .font_family(theme.mono_font_family.clone())
                                    .font_features(tabular_nums())
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.warning)
                                    .child(format!(
                                        "Auto-stop in {:.0}s",
                                        (active_timeout as f64 - elapsed_secs).max(0.0)
                                    )),
                            )
                        })
                        .child(
                            Button::new(SharedString::from(format!("con-stop-{}", self.tab_id)))
                                .danger()
                                .xsmall()
                                .border_2()
                                .border_color(brutal_ink(is_dark))
                                .shadow(brutal_shadow(is_dark, 1.5))
                                .icon(Icon::empty().path("icons/square.svg"))
                                .label(if is_cancelling { "Force Stop" } else { "Stop" })
                                .tooltip(if is_cancelling {
                                    "Force-kill DB session & close stuck connection immediately"
                                        .to_string()
                                } else {
                                    tooltip_with_shortcut(
                                        "Stop running query cleanly (click again to Force Stop)",
                                        SHORTCUT_CANCEL,
                                    )
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(id) = cur_ds_id {
                                        if is_cancelling {
                                            if let Some(cb) = &on_force {
                                                cb(id, cx);
                                            }
                                        } else {
                                            this.mark_cancelling(cx);
                                            if let Some(cb) = &on_cancel {
                                                cb(id, cx);
                                            }
                                        }
                                    }
                                })),
                        )
                    })
                    .child(
                        Button::new(SharedString::from(format!("con-ds-{}", self.tab_id)))
                            .outline()
                            .xsmall()
                            .bg(theme.sidebar)
                            .border_1()
                            .border_color(brutal_ink(is_dark))
                            .icon(Icon::empty().path("icons/hard-drive.svg"))
                            .label(format!("{ds_label} ▾"))
                            .tooltip("Select target Data Source or Schema")
                            .dropdown_menu(move |mut menu, _, _| {
                                menu = menu.scrollable(true).max_h(px(360.0));
                                let sources =
                                    on_list_ds.as_ref().map(|cb| cb()).unwrap_or_else(|| {
                                        on_cycle
                                            .as_ref()
                                            .and_then(|c| c(cur_ds_id))
                                            .into_iter()
                                            .collect()
                                    });

                                menu = menu.label("Target Data Source");
                                if sources.is_empty() {
                                    menu = menu.item(
                                        PopupMenuItem::new("No Data Sources — press ⌘N to connect")
                                            .disabled(true),
                                    );
                                } else {
                                    for ds in sources {
                                        let is_selected = Some(ds.id) == cur_ds_id;
                                        let label = format!(
                                            "[{}] {} ({})",
                                            ds.env_tag.label(),
                                            ds.name,
                                            ds.dialect.display_name()
                                        );
                                        let w = weak_console.clone();
                                        let ds_pick = ds.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new(label)
                                                .checked(is_selected)
                                                .on_click(move |_, _, cx| {
                                                    let _ = w.update(cx, |this, cx| {
                                                        this.set_data_source(
                                                            Some(ds_pick.clone()),
                                                            cx,
                                                        );
                                                    });
                                                }),
                                        );
                                    }
                                }

                                if let (Some(ds_id), Some(cat)) = (cur_ds_id, &cat_for_menu)
                                    && let Ok(visible) = cat.list_visible_schemas(ds_id, Some(60))
                                    && !visible.is_empty()
                                {
                                    menu = menu.separator().label("Schema / Database");
                                    for s in visible {
                                        let is_cur = cur_schema
                                            .as_deref()
                                            .is_some_and(|cur| cur == s.schema_name);
                                        let schema_name = s.schema_name.clone();
                                        let w = weak_console.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new(schema_name.clone())
                                                .checked(is_cur)
                                                .on_click(move |_, _, cx| {
                                                    let _ = w.update(cx, |this, cx| {
                                                        this.set_active_schema(
                                                            schema_name.clone(),
                                                            cx,
                                                        );
                                                    });
                                                }),
                                        );
                                    }
                                }

                                menu
                            }),
                    )
                    .child(
                        Button::new(SharedString::from(format!("con-fmt-{}", self.tab_id)))
                            .ghost()
                            .xsmall()
                            .label("Format")
                            .tooltip("Format SQL / Selection (⌘⇧↩ or ⌘⌥L)")
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.format_buffer(w, cx);
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("con-cmp-{}", self.tab_id)))
                            .ghost()
                            .xsmall()
                            .label("Complete")
                            .tooltip("Schema-aware caret autocomplete & smart FK JOIN ON (⌃Space)")
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.editor.update(cx, |ed, cx| ed.show_completions(w, cx));
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("con-int-{}", self.tab_id)))
                            .ghost()
                            .xsmall()
                            .label("Fixes")
                            .tooltip("Quick-Fix Intentions (⌥↩)")
                            .on_click(cx.listener(|this, _, w, cx| {
                                if let Some(cb) = this.callbacks.on_intentions.clone() {
                                    let sql = this.extract_sql_to_run(false, cx);
                                    let off = this.cursor_offset(cx);
                                    cb(
                                        this.tab_id.clone(),
                                        sql,
                                        off,
                                        this.data_source.clone(),
                                        w,
                                        cx,
                                    );
                                }
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("con-tpl-{}", self.tab_id)))
                            .ghost()
                            .xsmall()
                            .label("Templates")
                            .tooltip("Insert SQL live template (14 built-in)")
                            .on_click(cx.listener(|this, _, w, cx| {
                                if let Some(cb) = this.callbacks.on_templates.clone() {
                                    let full = this.editor.read(cx).value().to_string();
                                    let off = this.cursor_offset(cx);
                                    cb(
                                        this.tab_id.clone(),
                                        full,
                                        off,
                                        this.data_source.clone(),
                                        w,
                                        cx,
                                    );
                                }
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("con-exp-{}", self.tab_id)))
                            .ghost()
                            .xsmall()
                            .label("Explain")
                            .tooltip("Show EXPLAIN plan tree")
                            .on_click(cx.listener(|this, _, w, cx| {
                                let sql = this.extract_sql_to_run(false, cx);
                                if !sql.trim().is_empty()
                                    && let Some(cb) = this.callbacks.on_explain.clone()
                                {
                                    cb(sql, this.data_source.clone(), false, w, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("con-anl-{}", self.tab_id)))
                            .ghost()
                            .xsmall()
                            .label("Analyze")
                            .tooltip("Run EXPLAIN ANALYZE plan")
                            .on_click(cx.listener(|this, _, w, cx| {
                                let sql = this.extract_sql_to_run(false, cx);
                                if !sql.trim().is_empty()
                                    && let Some(cb) = this.callbacks.on_explain.clone()
                                {
                                    cb(sql, this.data_source.clone(), true, w, cx);
                                }
                            })),
                    )
                    .child(
                        h_flex()
                            .ml_auto()
                            .gap_1()
                            .items_center()
                            .child({
                                let w_to = cx.weak_entity();
                                let cur_ov = self.timeout_override_secs;
                                let ds_default_secs = self
                                    .data_source
                                    .as_ref()
                                    .map_or(rudmes_core::DEFAULT_QUERY_TIMEOUT_SECS, |d| {
                                        d.effective_query_timeout_secs()
                                    });
                                Button::new(SharedString::from(format!(
                                    "con-timeout-{}",
                                    self.tab_id
                                )))
                                .ghost()
                                .xsmall()
                                .label(timeout_pill_label)
                                .tooltip(
                                    "Auto-stop query threshold (prevents hung queries & server DB locks)",
                                )
                                .dropdown_menu(move |mut menu, _, _| {
                                    let w0 = w_to.clone();
                                    menu = menu
                                        .label("Query Auto-Stop Threshold")
                                        .item(
                                            PopupMenuItem::new(format!(
                                                "Auto (Data Source default: {ds_default_secs}s)"
                                            ))
                                            .checked(cur_ov.is_none())
                                            .on_click(move |_, _, cx| {
                                                let _ = w0.update(cx, |this, cx| {
                                                    this.set_timeout_override(None, cx);
                                                });
                                            }),
                                        )
                                        .separator();
                                    for (secs, lbl) in [
                                        (30u64, "30 seconds"),
                                        (45u64, "45 seconds (PROD safe)"),
                                        (60u64, "60 seconds (Default)"),
                                        (120u64, "2 minutes"),
                                        (300u64, "5 minutes"),
                                        (0u64, "Off (Unlimited — manual stop only)"),
                                    ] {
                                        let w_i = w_to.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new(lbl)
                                                .checked(cur_ov == Some(secs))
                                                .on_click(move |_, _, cx| {
                                                    let _ = w_i.update(cx, |this, cx| {
                                                        this.set_timeout_override(Some(secs), cx);
                                                    });
                                                }),
                                        );
                                    }
                                    menu
                                })
                            })
                            .child(
                                Button::new(SharedString::from(format!("con-tx-{}", self.tab_id)))
                                    .ghost()
                                    .xsmall()
                                    .label(if self.auto_commit {
                                        "Tx: Auto"
                                    } else {
                                        "Tx: Manual"
                                    })
                                    .tooltip("Toggle Auto-commit / Manual transaction mode")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_tx_mode(cx);
                                    })),
                            )
                            .when(!self.auto_commit || self.in_transaction, |this| {
                                let ds_c = ds_for_tx.clone();
                                let ds_r = ds_for_tx.clone();
                                let cb_c = on_commit.clone();
                                let cb_r = on_rollback.clone();
                                this.child(
                                    Button::new(SharedString::from(format!(
                                        "con-commit-{}",
                                        self.tab_id
                                    )))
                                    .outline()
                                    .xsmall()
                                    .label("Commit")
                                    .tooltip(tooltip_with_shortcut(
                                        "Commit transaction",
                                        SHORTCUT_COMMIT,
                                    ))
                                    .on_click(
                                        move |_, _, cx| {
                                            if let (Some(ds), Some(cb)) = (&ds_c, &cb_c) {
                                                cb(ds.clone(), cx);
                                            }
                                        },
                                    ),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "con-rb-{}",
                                        self.tab_id
                                    )))
                                    .ghost()
                                    .xsmall()
                                    .label("Rollback")
                                    .tooltip("Rollback transaction")
                                    .on_click(
                                        move |_, _, cx| {
                                            if let (Some(ds), Some(cb)) = (&ds_r, &cb_r) {
                                                cb(ds.clone(), cx);
                                            }
                                        },
                                    ),
                                )
                            })
                            .child(
                                Button::new(SharedString::from(format!(
                                    "con-param-{}",
                                    self.tab_id
                                )))
                                .ghost()
                                .xsmall()
                                .label(if self.use_parameters {
                                    "Params: ON"
                                } else {
                                    "Params: OFF"
                                })
                                .tooltip(
                                    "Enable/disable parameter extraction (:name, $1, ?, ${var})",
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.use_parameters = !this.use_parameters;
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                Button::new(SharedString::from(format!("con-bm-{}", self.tab_id)))
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::empty().path("icons/star.svg"))
                                    .tooltip("Bookmark current SQL line (⌘F3)")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(cb) = &on_bm {
                                            cb(
                                                this.title.to_string(),
                                                cur_ds_id,
                                                this.current_line(cx),
                                                cx,
                                            );
                                        }
                                    })),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .size_full()
                    .font_family(theme.mono_font_family.clone())
                    .font_features(tabular_nums())
                    .child(
                        Editor::new(&self.editor)
                            .h(gpui::relative(1.0))
                            .bordered(false)
                            .appearance(false),
                    ),
            )
            .when_some(self.ghost.suggestion.clone(), |d, suggestion| {
                let provider = self.ghost.provider_label;
                d.child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .px_2()
                        .py_1()
                        .border_t_1()
                        .border_color(theme.border)
                        .bg(theme.muted)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.primary)
                                .child(format!("AI ({provider}):")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .font_family(theme.mono_font_family.clone())
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .truncate()
                                .child(suggestion.replace('\n', " ")),
                        )
                        .child(
                            Button::new(SharedString::from(format!("gh-acc-{}", self.tab_id)))
                                .primary()
                                .xsmall()
                                .label("Accept (Tab)")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some(text) = this.ghost.accept_all() {
                                        this.append_snippet(text, window, cx);
                                    }
                                })),
                        )
                        .child(
                            Button::new(SharedString::from(format!("gh-word-{}", self.tab_id)))
                                .outline()
                                .xsmall()
                                .label("Word (⌘→)")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some(word) = this.ghost.accept_next_word() {
                                        this.append_snippet(word, window, cx);
                                    }
                                })),
                        )
                        .child(
                            Button::new(SharedString::from(format!("gh-esc-{}", self.tab_id)))
                                .ghost()
                                .xsmall()
                                .label("Dismiss")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.ghost.dismiss();
                                    cx.notify();
                                })),
                        ),
                )
            })
    }
}

fn compute_toolbar_labels(ed: &EditorState, dialect: DialectId) -> (String, String, String) {
    let selected = ed.selected_text().to_string();
    let full = ed.value().to_string();
    let all_stmts = rudmes_sql::split_statements(&full, dialect);
    let script_lbl = if all_stmts.len() > 1 {
        format!("Script ({})", all_stmts.len())
    } else {
        "Script".to_string()
    };
    if !selected.trim().is_empty() {
        let sel_count = rudmes_sql::split_statements(&selected, dialect)
            .len()
            .max(1);
        let lbl = if sel_count > 1 {
            format!("Run Selection ({sel_count})")
        } else {
            "Run Selection".to_string()
        };
        return (
            lbl,
            tooltip_with_shortcut("Execute selected SQL sequentially", SHORTCUT_EXECUTE),
            script_lbl,
        );
    }

    let cursor = ed.cursor();
    let active_stmt = all_stmts
        .iter()
        .find(|s| cursor >= s.start_byte && cursor <= s.end_byte)
        .or_else(|| all_stmts.iter().rev().find(|s| s.start_byte <= cursor))
        .or_else(|| all_stmts.first());
    if let Some(stmt) = active_stmt {
        let lbl = if stmt.start_line == stmt.end_line {
            format!("Run (L{})", stmt.start_line)
        } else {
            format!("Run (L{}–L{})", stmt.start_line, stmt.end_line)
        };
        (
            lbl,
            tooltip_with_shortcut(
                "Execute statement at caret (or choose subquery)",
                SHORTCUT_EXECUTE,
            ),
            script_lbl,
        )
    } else {
        (
            "Run".to_string(),
            tooltip_with_shortcut("Execute statement or selection", SHORTCUT_EXECUTE),
            script_lbl,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_replace_range_replaces_typed_prefix_only() {
        let sql = "select * from tr_sales";
        let r = word_replace_range(sql, sql.len());
        assert_eq!(r.start, Position::new(0, 14));
        assert_eq!(r.end, Position::new(0, 22));

        let qualified = "SELECT u.em FROM users u";
        let r_col = word_replace_range(qualified, 11);
        assert_eq!(r_col.start, Position::new(0, 9));
        assert_eq!(r_col.end, Position::new(0, 11));

        let after_dot = "SELECT u.";
        let r_dot = word_replace_range(after_dot, after_dot.len());
        assert_eq!(r_dot.start, Position::new(0, 9));
        assert_eq!(r_dot.end, Position::new(0, 9));

        let multi = "SELECT *\nFROM tr_sales";
        let r_multi = word_replace_range(multi, multi.len());
        assert_eq!(r_multi.start, Position::new(1, 5));
        assert_eq!(r_multi.end, Position::new(1, 13));
    }
}
