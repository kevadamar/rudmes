//! Bottom-drawer Query Results panel (`P2-09`) supporting zero-clone rendering,
//! multiple scrollable result tabs, Pin/Rename/Close menus, DataGrip-style cell/range
//! selection (`Click`, `Shift+Click`, `Arrows`, `⌘C`, `⌘A`, double-click value inspector),
//! right-click copy (`Value`, `TSV`, `CSV`, `JSON`, `SQL IN`), and error-to-line jump.

use crate::phase5_dialogs::open_export_dialog;
use crate::theme::{brutal_ink, brutal_shadow, brutal_tint, tabular_nums};
use gpui::{
    App, AppContext as _, Axis, ClipboardItem, Context, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled, UniformListScrollHandle, Window, div,
    point, prelude::FluentBuilder as _, px, uniform_list,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::dock::{BasePanel, Panel, PanelEvent};
use gpui_component::input::{Editor, EditorState, Input, InputState};
use gpui_component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_component::scroll::{ScrollableMask, Scrollbar};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use rudmes_core::{ColumnMeta, DataSourceConfig, DataSourceId, DialectId, ErrorLocation, SqlValue};
use rudmes_grid::ChunkedColumnStore;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Live execution metadata shown inside [`ResultsPanel`] while a SQL query is running.
#[derive(Debug, Clone)]
pub struct ExecutingQueryState {
    pub ds_id: DataSourceId,
    pub ds_name: String,
    pub sql_preview: String,
    pub started_at: Instant,
    pub timeout_secs: u64,
    pub stmt_index: usize,
    pub stmt_total: usize,
    pub cancelling: bool,
}

/// One executed result set tab payload passed into [`ResultsPanel`].
#[derive(Debug, Clone)]
pub struct ResultTab {
    pub id: u64,
    pub title: String,
    pub pinned: bool,
    pub sql_preview: String,
    pub data_source: Option<DataSourceConfig>,
    pub bound_params: Vec<SqlValue>,
    pub refreshing: bool,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub affected_rows: Option<u64>,
    pub exec_ms: f64,
    pub fetch_ms: f64,
    pub error: Option<String>,
    pub error_location: Option<ErrorLocation>,
    pub timed_out: bool,
    pub timed_out_secs: Option<u64>,
    pub source_tab_id: Option<String>,
}

/// Internal `Arc`-backed storage for zero-clone `render()` frames even on 50k+ row result sets.
#[derive(Debug, Clone)]
struct StoredResultTab {
    id: u64,
    title: String,
    pinned: bool,
    sql_preview: String,
    data_source: Option<DataSourceConfig>,
    bound_params: Vec<SqlValue>,
    refreshing: bool,
    columns: Arc<Vec<String>>,
    rows: Arc<Vec<Vec<String>>>,
    col_widths: Arc<Vec<f32>>,
    affected_rows: Option<u64>,
    exec_ms: f64,
    fetch_ms: f64,
    error: Option<String>,
    error_location: Option<ErrorLocation>,
    timed_out: bool,
    timed_out_secs: Option<u64>,
    source_tab_id: Option<String>,
}

impl StoredResultTab {
    fn from_tab(tab: ResultTab) -> Self {
        let widths = compute_result_col_widths(&tab.columns, &tab.rows);
        Self {
            id: tab.id,
            title: tab.title,
            pinned: tab.pinned,
            sql_preview: tab.sql_preview,
            data_source: tab.data_source,
            bound_params: tab.bound_params,
            refreshing: tab.refreshing,
            columns: Arc::new(tab.columns),
            rows: Arc::new(tab.rows),
            col_widths: Arc::new(widths),
            affected_rows: tab.affected_rows,
            exec_ms: tab.exec_ms,
            fetch_ms: tab.fetch_ms,
            error: tab.error,
            error_location: tab.error_location,
            timed_out: tab.timed_out,
            timed_out_secs: tab.timed_out_secs,
            source_tab_id: tab.source_tab_id,
        }
    }

    fn recompute_widths(&mut self) {
        self.col_widths = Arc::new(compute_result_col_widths(&self.columns, &self.rows));
    }

    fn to_store(&self) -> ChunkedColumnStore {
        columns_rows_to_store(&self.columns, &self.rows)
    }
}

/// Rectangular cell selection inside the active result tab (`anchor` → `focus`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellSelection {
    pub anchor: (usize, usize),
    pub focus: (usize, usize),
}

impl CellSelection {
    #[must_use]
    pub const fn single(row: usize, col: usize) -> Self {
        Self {
            anchor: (row, col),
            focus: (row, col),
        }
    }

    /// Returns `(min_row, max_row, min_col, max_col)` inclusive.
    #[must_use]
    pub fn bounds(self) -> (usize, usize, usize, usize) {
        (
            self.anchor.0.min(self.focus.0),
            self.anchor.0.max(self.focus.0),
            self.anchor.1.min(self.focus.1),
            self.anchor.1.max(self.focus.1),
        )
    }

    #[must_use]
    pub fn contains(self, row: usize, col: usize) -> bool {
        let (r0, r1, c0, c1) = self.bounds();
        row >= r0 && row <= r1 && col >= c0 && col <= c1
    }

    #[must_use]
    pub fn dims(self) -> (usize, usize) {
        let (r0, r1, c0, c1) = self.bounds();
        (r1 - r0 + 1, c1 - c0 + 1)
    }

    #[must_use]
    pub fn is_single(self) -> bool {
        self.anchor == self.focus
    }
}

pub type JumpToErrorCb = Rc<dyn Fn(Option<String>, u32, u32, String, &mut Window, &mut App)>;
pub type RefreshResultTabCb =
    Rc<dyn Fn(u64, String, Option<DataSourceConfig>, Vec<SqlValue>, &mut Window, &mut App)>;
pub type StopQueryCb = Rc<dyn Fn(DataSourceId, &mut App)>;
pub type RetryLongerCb =
    Rc<dyn Fn(u64, String, Option<DataSourceConfig>, Vec<SqlValue>, u64, &mut Window, &mut App)>;

/// Dockable bottom drawer panel displaying streaming result sets cleanly.
pub struct ResultsPanel {
    focus_handle: FocusHandle,
    tabs: Vec<StoredResultTab>,
    active_ix: usize,
    next_id: u64,
    executing: Option<ExecutingQueryState>,
    exec_timer_task: Option<gpui::Task<()>>,
    selection: Option<CellSelection>,
    copy_feedback: Option<String>,
    copy_feedback_task: Option<gpui::Task<()>>,
    scroll_handle: UniformListScrollHandle,
    h_scroll_handle: ScrollHandle,
    tabs_scroll_handle: ScrollHandle,
    on_jump_error: Option<JumpToErrorCb>,
    on_refresh_tab: Option<RefreshResultTabCb>,
    on_stop_query: Option<StopQueryCb>,
    on_force_stop_query: Option<StopQueryCb>,
    on_retry_longer: Option<RetryLongerCb>,
}

impl std::fmt::Debug for ResultsPanel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResultsPanel")
            .field("tabs", &self.tabs.len())
            .field("active_ix", &self.active_ix)
            .finish_non_exhaustive()
    }
}

impl ResultsPanel {
    #[must_use]
    pub fn new(
        on_jump_error: Option<JumpToErrorCb>,
        on_refresh_tab: Option<RefreshResultTabCb>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            tabs: Vec::new(),
            active_ix: 0,
            next_id: 1,
            executing: None,
            exec_timer_task: None,
            selection: None,
            copy_feedback: None,
            copy_feedback_task: None,
            scroll_handle: UniformListScrollHandle::new(),
            h_scroll_handle: ScrollHandle::new(),
            tabs_scroll_handle: ScrollHandle::new(),
            on_jump_error,
            on_refresh_tab,
            on_stop_query: None,
            on_force_stop_query: None,
            on_retry_longer: None,
        }
    }

    /// Wires Stop, Force Stop, and Retry-with-longer-timeout callbacks from [`crate::WorkspaceShell`].
    pub fn set_execution_callbacks(
        &mut self,
        on_stop: Option<StopQueryCb>,
        on_force_stop: Option<StopQueryCb>,
        on_retry_longer: Option<RetryLongerCb>,
    ) {
        self.on_stop_query = on_stop;
        self.on_force_stop_query = on_force_stop;
        self.on_retry_longer = on_retry_longer;
    }

    /// Shows the live Executing banner & progress bar inside Results (`0%` idle CPU when stopped).
    pub fn set_executing(&mut self, state: ExecutingQueryState, cx: &mut Context<Self>) {
        self.executing = Some(state);
        if self.exec_timer_task.is_none() {
            self.exec_timer_task = Some(cx.spawn(async move |weak, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(200))
                        .await;
                    let keep = weak
                        .update(cx, |this, cx| {
                            if this.executing.is_some() {
                                cx.notify();
                                true
                            } else {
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

    /// Marks the active executing banner as cancelling (escalating button to `Force Stop`).
    pub fn mark_executing_cancelling(&mut self, ds_id: DataSourceId, cx: &mut Context<Self>) {
        if let Some(exec) = &mut self.executing
            && exec.ds_id == ds_id
        {
            exec.cancelling = true;
            cx.notify();
        }
    }

    /// Clears the live Executing banner and stops the 200ms timer (`0%` idle CPU).
    pub fn clear_executing(&mut self, cx: &mut Context<Self>) {
        if self.executing.take().is_some() {
            self.exec_timer_task = None;
            cx.notify();
        }
    }

    /// Marks an existing result tab as refreshing (or finished).
    pub fn set_tab_refreshing(&mut self, tab_id: u64, refreshing: bool, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            tab.refreshing = refreshing;
            cx.notify();
        }
    }

    /// Replaces the payload of an existing result tab in-place (preserving pin state & title).
    #[allow(clippy::too_many_arguments)]
    pub fn replace_tab_result(
        &mut self,
        tab_id: u64,
        columns: Vec<String>,
        rows: Vec<Vec<String>>,
        affected_rows: Option<u64>,
        exec_ms: f64,
        fetch_ms: f64,
        error: Option<String>,
        error_location: Option<ErrorLocation>,
        timed_out: bool,
        timed_out_secs: Option<u64>,
        done: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(pos) = self.tabs.iter().position(|t| t.id == tab_id) {
            let tab = &mut self.tabs[pos];
            tab.columns = Arc::new(columns);
            tab.rows = Arc::new(rows);
            tab.recompute_widths();
            tab.affected_rows = affected_rows;
            tab.exec_ms = exec_ms;
            tab.fetch_ms = fetch_ms;
            tab.error = error;
            tab.error_location = error_location;
            tab.timed_out = timed_out;
            tab.timed_out_secs = timed_out_secs;
            tab.refreshing = !done;
            if pos == self.active_ix {
                self.selection = None;
            }
            cx.notify();
        }
    }

    /// Inserts or replaces an unpinned result tab (respects pinned tabs!).
    /// Returns the assigned tab ID so streamed continuation batches target it accurately.
    pub fn push_result(&mut self, tab: ResultTab, cx: &mut Context<Self>) -> u64 {
        self.push_result_with_mode(tab, true, cx)
    }

    /// Inserts a result tab; when `reuse_unpinned` is `false` (used for statements `#2..N`
    /// of a multi-statement selection or script), opens a dedicated new tab so earlier
    /// result sets from the same run are preserved side by side just like DataGrip.
    pub fn push_result_with_mode(
        &mut self,
        mut tab: ResultTab,
        reuse_unpinned: bool,
        cx: &mut Context<Self>,
    ) -> u64 {
        let assigned_id = self.next_id;
        tab.id = assigned_id;
        self.next_id += 1;
        let stored = StoredResultTab::from_tab(tab);

        if reuse_unpinned && let Some(pos) = self.tabs.iter().position(|t| !t.pinned) {
            self.tabs[pos] = stored;
            self.active_ix = pos;
        } else {
            self.tabs.push(stored);
            self.active_ix = self.tabs.len().saturating_sub(1);
        }
        self.selection = None;
        cx.notify();
        assigned_id
    }

    /// Appends rows streamed from a bounded driver channel into the active tab.
    pub fn append_batch(&mut self, rows: Vec<Vec<String>>, fetch_ms: f64, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get_mut(self.active_ix) {
            let prev_len = tab.rows.len();
            Arc::make_mut(&mut tab.rows).extend(rows);
            if prev_len < 40 {
                tab.recompute_widths();
            }
            tab.fetch_ms = fetch_ms;
            cx.notify();
        }
    }

    /// Appends rows streamed from a bounded driver channel into a specific tab ID.
    pub fn append_batch_to_tab(
        &mut self,
        tab_id: u64,
        rows: Vec<Vec<String>>,
        exec_ms: f64,
        fetch_ms: f64,
        affected_rows: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            let prev_len = tab.rows.len();
            Arc::make_mut(&mut tab.rows).extend(rows);
            if prev_len < 40 {
                tab.recompute_widths();
            }
            tab.exec_ms = exec_ms;
            tab.fetch_ms = fetch_ms;
            if affected_rows.is_some() {
                tab.affected_rows = affected_rows;
            }
            cx.notify();
        }
    }

    /// Renames a result tab by ID.
    pub fn rename_tab(&mut self, tab_id: u64, new_title: String, cx: &mut Context<Self>) {
        let trimmed = new_title.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            tab.title = trimmed.to_string();
            cx.notify();
        }
    }

    fn set_copy_feedback(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.copy_feedback = Some(msg.into());
        self.copy_feedback_task = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = weak.update(cx, |this, cx| {
                this.copy_feedback = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn write_clipboard_with_notice(
        &mut self,
        text: String,
        notice: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.set_copy_feedback(notice, cx);
    }

    fn select_cell(
        &mut self,
        row: usize,
        col: usize,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window, cx);
        self.selection = Some(match (extend, self.selection) {
            (true, Some(prev)) => CellSelection {
                anchor: prev.anchor,
                focus: (row, col),
            },
            _ => CellSelection::single(row, col),
        });
        cx.notify();
    }

    fn select_column(&mut self, col: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_ix) else {
            return;
        };
        if tab.rows.is_empty() || col >= tab.columns.len() {
            return;
        }
        self.focus_handle.focus(window, cx);
        self.selection = Some(CellSelection {
            anchor: (0, col),
            focus: (tab.rows.len() - 1, col),
        });
        cx.notify();
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_ix) else {
            return;
        };
        if tab.rows.is_empty() || tab.columns.is_empty() {
            return;
        }
        self.selection = Some(CellSelection {
            anchor: (0, 0),
            focus: (tab.rows.len() - 1, tab.columns.len() - 1),
        });
        cx.notify();
    }

    fn copy_active_selection(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_ix) else {
            return;
        };
        let Some(sel) = self.selection else {
            return;
        };
        let text = format_selection_tsv(&tab.rows, sel);
        let (nr, nc) = sel.dims();
        let label = if sel.is_single() {
            "Copied value".to_string()
        } else {
            format!("Copied {nr}×{nc} cells")
        };
        self.write_clipboard_with_notice(text, label, cx);
    }

    fn copy_cell_value(&mut self, row: usize, col: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_ix) else {
            return;
        };
        let val = cell_text(&tab.rows, row, col).to_string();
        self.write_clipboard_with_notice(val, "Copied value", cx);
    }

    fn copy_row_csv(&mut self, row_ix: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_ix) else {
            return;
        };
        let Some(row) = tab.rows.get(row_ix) else {
            return;
        };
        let csv = format_row_csv(row, tab.columns.len());
        self.write_clipboard_with_notice(csv, "Copied row (CSV)", cx);
    }

    fn copy_row_json(&mut self, row_ix: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_ix) else {
            return;
        };
        let Some(row) = tab.rows.get(row_ix) else {
            return;
        };
        let json = format_row_json(&tab.columns, row);
        self.write_clipboard_with_notice(json, "Copied row (JSON)", cx);
    }

    fn copy_column_sql_in(&mut self, col_ix: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active_ix) else {
            return;
        };
        let row_range = match self.selection {
            Some(sel) if !sel.is_single() => {
                let (r0, r1, _, _) = sel.bounds();
                r0..=r1.min(tab.rows.len().saturating_sub(1))
            }
            _ => 0..=tab.rows.len().saturating_sub(1),
        };
        if tab.rows.is_empty() {
            return;
        }
        let sql_in = format_column_sql_in(&tab.rows, col_ix, row_range);
        self.write_clipboard_with_notice(sql_in, "Copied SQL IN (…)", cx);
    }

    fn open_cell_inspector(
        &self,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(self.active_ix) else {
            return;
        };
        let col_name = tab
            .columns
            .get(col)
            .cloned()
            .unwrap_or_else(|| format!("col_{col}"));
        let value = cell_text(&tab.rows, row, col).to_string();
        let value_copy = value.clone();
        let input = cx.new(|cx| {
            EditorState::new(window, cx)
                .soft_wrap(true)
                .default_value(value)
        });
        let weak = cx.weak_entity();
        let initial_focus = std::cell::Cell::new(true);
        let title = format!("Cell Value — {col_name} (row {})", row + 1);
        window.open_dialog(cx, move |dialog, window, cx| {
            let val_btn = value_copy.clone();
            let weak_btn = weak.clone();
            if initial_focus.replace(false) {
                input.read(cx).focus_handle(cx).focus(window, cx);
            }
            let theme = cx.theme();
            let ink = brutal_ink(theme.mode.is_dark());
            let muted_fg = theme.muted_foreground;
            dialog
                .title(title.clone())
                .width(px(560.0))
                .child(
                    v_flex()
                        .gap_1p5()
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted_fg)
                                .child("Select any part of the text below or press Copy All."),
                        )
                        .child(div().h(px(220.0)).w_full().child(Editor::new(&input))),
                )
                .footer(
                    h_flex()
                        .w_full()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("cell-insp-close")
                                .ghost()
                                .xsmall()
                                .label("Close")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("cell-insp-copy")
                                .primary()
                                .xsmall()
                                .border_1()
                                .border_color(ink)
                                .icon(Icon::empty().path("icons/copy.svg"))
                                .label("Copy All")
                                .on_click(move |_, w, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        val_btn.clone(),
                                    ));
                                    let _ = weak_btn.update(cx, |this, cx| {
                                        this.set_copy_feedback("Copied value", cx);
                                    });
                                    w.close_dialog(cx);
                                }),
                        ),
                )
        });
    }

    fn handle_key_down(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        let cmd_or_ctrl = ks.modifiers.platform || ks.modifiers.control;
        let shift = ks.modifiers.shift;
        let key = ks.key.as_str();

        if cmd_or_ctrl && key.eq_ignore_ascii_case("c") {
            if self.selection.is_some() {
                self.copy_active_selection(cx);
                cx.stop_propagation();
            }
            return;
        }
        if cmd_or_ctrl && key.eq_ignore_ascii_case("a") {
            self.select_all(cx);
            cx.stop_propagation();
            return;
        }
        if key == "escape" {
            if self.selection.take().is_some() {
                cx.notify();
                cx.stop_propagation();
            }
            return;
        }

        let Some(tab) = self.tabs.get(self.active_ix) else {
            return;
        };
        let max_r = tab.rows.len().saturating_sub(1);
        let max_c = tab.columns.len().saturating_sub(1);
        if tab.rows.is_empty() || tab.columns.is_empty() {
            return;
        }

        let (dr, dc): (isize, isize) = match key {
            "up" => (-1, 0),
            "down" => (1, 0),
            "left" => (0, -1),
            "right" => (0, 1),
            _ => return,
        };
        let cur = self
            .selection
            .unwrap_or_else(|| CellSelection::single(0, 0));
        let next_r = (cur.focus.0 as isize + dr).clamp(0, max_r as isize) as usize;
        let next_c = (cur.focus.1 as isize + dc).clamp(0, max_c as isize) as usize;
        self.selection = Some(if shift {
            CellSelection {
                anchor: cur.anchor,
                focus: (next_r, next_c),
            }
        } else {
            CellSelection::single(next_r, next_c)
        });
        self.scroll_handle
            .scroll_to_item(next_r, gpui::ScrollStrategy::Nearest);
        cx.notify();
        cx.stop_propagation();
    }

    fn export_tab_by_id(&self, tab_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) else {
            return;
        };
        if tab.error.is_some() || tab.columns.is_empty() {
            return;
        }
        let store = Arc::new(tab.to_store());
        let table = infer_table_name_from_sql(&tab.sql_preview, &tab.title);
        let dialect = tab
            .data_source
            .as_ref()
            .map_or(DialectId::PostgreSql, |ds| ds.dialect);
        open_export_dialog(store, table, dialect, window, cx);
    }

    fn refresh_tab_by_id(&self, tab_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cb) = self.on_refresh_tab.clone() else {
            return;
        };
        let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id) else {
            return;
        };
        if tab.refreshing || tab.data_source.is_none() || tab.sql_preview.trim().is_empty() {
            return;
        }
        cb(
            tab.id,
            tab.sql_preview.clone(),
            tab.data_source.clone(),
            tab.bound_params.clone(),
            window,
            cx,
        );
    }

    fn open_rename_dialog(
        &self,
        tab_id: u64,
        current_title: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(current_title));
        let weak = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _window, _cx| {
            let input_c = input.clone();
            let weak_c = weak.clone();
            dialog
                .title("Rename Result Tab")
                .width(px(360.0))
                .child(Input::new(&input).xsmall())
                .footer(
                    h_flex()
                        .w_full()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("res-rename-cancel")
                                .ghost()
                                .xsmall()
                                .label("Cancel")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("res-rename-save")
                                .primary()
                                .xsmall()
                                .label("Save")
                                .on_click(move |_, window, cx| {
                                    let val = input_c.read(cx).value().to_string();
                                    let _ = weak_c.update(cx, |this, cx| {
                                        this.rename_tab(tab_id, val, cx);
                                    });
                                    window.close_dialog(cx);
                                }),
                        ),
                )
        });
    }

    fn toggle_pin(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get_mut(ix) {
            tab.pinned = !tab.pinned;
            cx.notify();
        }
    }

    fn toggle_pin_by_id(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        if let Some(ix) = self.tabs.iter().position(|t| t.id == tab_id) {
            self.toggle_pin(ix, cx);
        }
    }

    fn close_tab(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.tabs.len() {
            self.tabs.remove(ix);
            if self.active_ix >= self.tabs.len() {
                self.active_ix = self.tabs.len().saturating_sub(1);
            }
            self.selection = None;
            cx.notify();
        }
    }

    fn close_tab_by_id(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        if let Some(ix) = self.tabs.iter().position(|t| t.id == tab_id) {
            self.close_tab(ix, cx);
        }
    }

    fn close_other_tabs(&mut self, keep_tab_id: u64, cx: &mut Context<Self>) {
        apply_close_other_tabs(&mut self.tabs, &mut self.active_ix, keep_tab_id);
        self.selection = None;
        cx.notify();
    }

    fn close_tabs_to_right(&mut self, anchor_tab_id: u64, cx: &mut Context<Self>) {
        apply_close_tabs_to_right(&mut self.tabs, &mut self.active_ix, anchor_tab_id);
        self.selection = None;
        cx.notify();
    }

    fn close_unpinned_tabs(&mut self, cx: &mut Context<Self>) {
        apply_close_unpinned_tabs(&mut self.tabs, &mut self.active_ix);
        self.selection = None;
        cx.notify();
    }

    fn close_all_tabs(&mut self, cx: &mut Context<Self>) {
        self.tabs.clear();
        self.active_ix = 0;
        self.selection = None;
        cx.notify();
    }

    fn nudge_tabs_scroll(&self, delta_x: f32) {
        let cur = self.tabs_scroll_handle.offset();
        let max_x = f32::from(self.tabs_scroll_handle.max_offset().x).max(0.0);
        let next_x = (f32::from(cur.x) + delta_x).clamp(-max_x, 0.0);
        self.tabs_scroll_handle.set_offset(point(px(next_x), cur.y));
    }
}

impl EventEmitter<PanelEvent> for ResultsPanel {}

impl Focusable for ResultsPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for ResultsPanel {
    fn panel_name(&self) -> &'static str {
        "results"
    }

    fn closable(&self, _cx: &App) -> bool {
        false
    }
}

impl Panel for ResultsPanel {
    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        SharedString::from("Results")
    }

    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(SharedString::from("Results"))
    }

    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }
}

impl Render for ResultsPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let is_dark = theme.mode.is_dark();
        let ink = brutal_ink(is_dark);
        let tint = brutal_tint(is_dark);
        let mono = theme.mono_font_family.clone();

        let executing_banner = self.executing.as_ref().map(|exec| {
            let elapsed = exec.started_at.elapsed().as_secs_f64();
            let timeout = exec.timeout_secs;
            let near_limit = timeout > 0 && elapsed >= (timeout as f64) * 0.75;
            let pct = if timeout > 0 {
                (elapsed / (timeout as f64)).clamp(0.03, 1.0) as f32
            } else {
                0.35
            };
            let accent = if exec.cancelling {
                theme.danger
            } else if near_limit {
                theme.warning
            } else {
                theme.primary
            };
            let ds_id = exec.ds_id;
            let is_cancelling = exec.cancelling;
            let on_stop = self.on_stop_query.clone();
            let on_force = self.on_force_stop_query.clone();
            let stmt_part = if exec.stmt_total > 1 {
                format!("statement {}/{} • ", exec.stmt_index + 1, exec.stmt_total)
            } else {
                String::new()
            };
            let time_part = if timeout > 0 {
                format!("{elapsed:.1}s / {timeout}s")
            } else {
                format!("{elapsed:.1}s")
            };
            let sql_one_line: String = exec
                .sql_preview
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let sql_short = if sql_one_line.len() > 110 {
                let mut cut = 110;
                while cut > 0 && !sql_one_line.is_char_boundary(cut) {
                    cut -= 1;
                }
                format!("{}…", &sql_one_line[..cut])
            } else {
                sql_one_line
            };

            v_flex()
                .w_full()
                .px_3()
                .py_2()
                .gap_1p5()
                .border_b_2()
                .border_color(accent)
                .bg(theme.background)
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .w(px(8.0))
                                .h(px(8.0))
                                .rounded_full()
                                .flex_shrink_0()
                                .bg(accent),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(theme.foreground)
                                .child(if is_cancelling {
                                    format!("Cancelling query on {}…", exec.ds_name)
                                } else {
                                    format!("Executing {stmt_part}on {}…", exec.ds_name)
                                }),
                        )
                        .child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded(px(3.0))
                                .bg(theme.muted)
                                .font_family(mono.clone())
                                .font_features(tabular_nums())
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(accent)
                                .child(time_part),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .font_family(mono.clone())
                                .text_color(theme.muted_foreground)
                                .truncate()
                                .child(sql_short),
                        )
                        .child(
                            Button::new("res-exec-stop")
                                .danger()
                                .xsmall()
                                .border_2()
                                .border_color(ink)
                                .shadow(brutal_shadow(is_dark, 1.5))
                                .icon(Icon::empty().path("icons/square.svg"))
                                .label(if is_cancelling {
                                    "Force Stop"
                                } else {
                                    "Stop (⌘F2)"
                                })
                                .tooltip(if is_cancelling {
                                    "Force-kill DB session & close stuck socket immediately"
                                } else {
                                    "Stop running query cleanly (click again to Force Stop)"
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if is_cancelling {
                                        if let Some(cb) = &on_force {
                                            cb(ds_id, cx);
                                        }
                                    } else {
                                        this.mark_executing_cancelling(ds_id, cx);
                                        if let Some(cb) = &on_stop {
                                            cb(ds_id, cx);
                                        }
                                    }
                                })),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(4.0))
                        .rounded_full()
                        .bg(theme.muted)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(gpui::relative(pct))
                                .rounded_full()
                                .bg(accent),
                        ),
                )
        });

        let Some(active) = self.tabs.get(self.active_ix) else {
            if let Some(banner) = executing_banner {
                return v_flex()
                    .size_full()
                    .bg(theme.sidebar)
                    .child(banner)
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("Waiting for first result batch from database server…"),
                    )
                    .into_any_element();
            }
            return v_flex()
                .size_full()
                .bg(theme.sidebar)
                .items_center()
                .justify_center()
                .px_6()
                .py_4()
                .child(
                    v_flex()
                        .max_w(px(400.0))
                        .px_5()
                        .py_4()
                        .gap_1p5()
                        .rounded(px(4.0))
                        .border_2()
                        .border_color(ink)
                        .bg(tint)
                        .shadow(brutal_shadow(is_dark, 3.0))
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::empty()
                                        .path("icons/layout-dashboard.svg")
                                        .small()
                                        .text_color(theme.foreground),
                                )
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(theme.foreground)
                                        .child("No query results yet"),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child("Open a SQL Console (⌘T) and press ⌘↩ to stream rows here."),
                        ),
                )
                .into_any_element();
        };

        // Clone ONLY lightweight O(1) metadata & Arc handles — ZERO row cloning per frame!
        let active_id = active.id;
        let active_title = active.title.clone();
        let active_refreshing = active.refreshing;
        let can_refresh = active.data_source.is_some() && !active.sql_preview.trim().is_empty();
        let can_export = active.error.is_none() && !active.columns.is_empty();
        let active_error = active.error.clone();
        let active_error_loc = active.error_location;
        let active_timed_out = active.timed_out;
        let active_timed_out_secs = active.timed_out_secs;
        let active_sql_for_retry = active.sql_preview.clone();
        let active_ds_for_retry = active.data_source.clone();
        let active_params_for_retry = active.bound_params.clone();
        let active_source_tab = active.source_tab_id.clone();
        let active_affected = active.affected_rows;
        let active_exec_ms = active.exec_ms;
        let active_fetch_ms = active.fetch_ms;
        let cols_arc = Arc::clone(&active.columns);
        let rows_arc = Arc::clone(&active.rows);
        let widths_arc = Arc::clone(&active.col_widths);

        let weak_self = cx.weak_entity();
        let tab_count = self.tabs.len();
        let show_scroll_arrows = tab_count > 3;
        let has_selection = self.selection.is_some();
        let copy_label = if let Some(ref msg) = self.copy_feedback {
            msg.clone()
        } else if let Some(sel) = self.selection {
            if sel.is_single() {
                "Copy".to_string()
            } else {
                let (nr, nc) = sel.dims();
                format!("Copy ({nr}×{nc})")
            }
        } else {
            "Copy".to_string()
        };

        let tab_items: Vec<_> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(ix, t)| {
                let is_active = ix == self.active_ix;
                let tab_id = t.id;
                let tab_title = t.title.clone();
                let is_pinned = t.pinned;
                let can_tab_refresh =
                    t.data_source.is_some() && !t.sql_preview.trim().is_empty() && !t.refreshing;
                let can_tab_export = t.error.is_none() && !t.columns.is_empty();
                let has_others = tab_count > 1;
                let has_right = ix + 1 < tab_count;
                let weak_menu = weak_self.clone();
                let has_refresh_cb = self.on_refresh_tab.is_some();
                let lbl = if t.pinned {
                    format!("[PIN] {}", t.title)
                } else {
                    t.title.clone()
                };

                h_flex()
                    .id(SharedString::from(format!("res-tab-wrap-{tab_id}")))
                    .flex_shrink_0()
                    .gap_0p5()
                    .px_1()
                    .rounded(px(3.0))
                    .items_center()
                    .when(is_active, |d| {
                        d.bg(tint)
                            .border_1()
                            .border_color(ink)
                            .shadow(brutal_shadow(is_dark, 1.5))
                    })
                    .when(!is_active, |d| d.hover(|s| s.bg(theme.muted)))
                    .child(
                        Button::new(SharedString::from(format!("res-tab-{tab_id}")))
                            .xsmall()
                            .ghost()
                            .label(lbl)
                            .tooltip("Click to switch • Right-click for tab options")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(pos) = this.tabs.iter().position(|x| x.id == tab_id) {
                                    this.active_ix = pos;
                                    this.selection = None;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("res-pin-{tab_id}")))
                            .xsmall()
                            .ghost()
                            .icon(Icon::empty().path(if is_pinned {
                                "icons/star-fill.svg"
                            } else {
                                "icons/star.svg"
                            }))
                            .tooltip("Pin / Unpin result tab")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_pin_by_id(tab_id, cx);
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("res-cls-{tab_id}")))
                            .xsmall()
                            .ghost()
                            .icon(Icon::empty().path("icons/close.svg"))
                            .tooltip("Close this result tab")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.close_tab_by_id(tab_id, cx);
                            })),
                    )
                    .context_menu(move |menu, _, _| {
                        let w_ref = weak_menu.clone();
                        let w_pin = weak_menu.clone();
                        let w_rename = weak_menu.clone();
                        let w_export = weak_menu.clone();
                        let w_close = weak_menu.clone();
                        let w_others = weak_menu.clone();
                        let w_right = weak_menu.clone();
                        let w_unpinned = weak_menu.clone();
                        let w_all = weak_menu.clone();
                        let title_for_rename = tab_title.clone();

                        menu.label(tab_title.clone())
                            .item(
                                PopupMenuItem::new("Refresh Tab")
                                    .icon(Icon::empty().path("icons/refresh-cw.svg"))
                                    .disabled(!can_tab_refresh || !has_refresh_cb)
                                    .on_click(move |_, window, cx| {
                                        let w = w_ref.clone();
                                        window.defer(cx, move |window, cx| {
                                            let _ = w.update(cx, |this, cx| {
                                                this.refresh_tab_by_id(tab_id, window, cx);
                                            });
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new(if is_pinned { "Unpin Tab" } else { "Pin Tab" })
                                    .icon(Icon::empty().path(if is_pinned {
                                        "icons/star-fill.svg"
                                    } else {
                                        "icons/star.svg"
                                    }))
                                    .on_click(move |_, _, cx| {
                                        let _ = w_pin.update(cx, |this, cx| {
                                            this.toggle_pin_by_id(tab_id, cx);
                                        });
                                    }),
                            )
                            .item(PopupMenuItem::new("Rename Tab…").on_click(
                                move |_, window, cx| {
                                    let w = w_rename.clone();
                                    let cur = title_for_rename.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = w.update(cx, |this, cx| {
                                            this.open_rename_dialog(tab_id, cur, window, cx);
                                        });
                                    });
                                },
                            ))
                            .item(
                                PopupMenuItem::new("Export Data (CSV / SQL INSERT / JSON)…")
                                    .icon(Icon::empty().path("icons/file-text.svg"))
                                    .disabled(!can_tab_export)
                                    .on_click(move |_, window, cx| {
                                        let w = w_export.clone();
                                        window.defer(cx, move |window, cx| {
                                            let _ = w.update(cx, |this, cx| {
                                                this.export_tab_by_id(tab_id, window, cx);
                                            });
                                        });
                                    }),
                            )
                            .separator()
                            .item(
                                PopupMenuItem::new("Close This Tab")
                                    .icon(Icon::empty().path("icons/close.svg"))
                                    .on_click(move |_, _, cx| {
                                        let _ = w_close.update(cx, |this, cx| {
                                            this.close_tab_by_id(tab_id, cx);
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("Close Other Tabs")
                                    .disabled(!has_others)
                                    .on_click(move |_, _, cx| {
                                        let _ = w_others.update(cx, |this, cx| {
                                            this.close_other_tabs(tab_id, cx);
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("Close Tabs to the Right")
                                    .disabled(!has_right)
                                    .on_click(move |_, _, cx| {
                                        let _ = w_right.update(cx, |this, cx| {
                                            this.close_tabs_to_right(tab_id, cx);
                                        });
                                    }),
                            )
                            .item(PopupMenuItem::new("Close Unpinned Tabs").on_click(
                                move |_, _, cx| {
                                    let _ = w_unpinned.update(cx, |this, cx| {
                                        this.close_unpinned_tabs(cx);
                                    });
                                },
                            ))
                            .item(
                                PopupMenuItem::new("Close All Tabs").on_click(move |_, _, cx| {
                                    let _ = w_all.update(cx, |this, cx| {
                                        this.close_all_tabs(cx);
                                    });
                                }),
                            )
                    })
            })
            .collect();

        let tab_strip = h_flex()
            .w_full()
            .px_2()
            .py_1()
            .gap_1p5()
            .border_b_2()
            .border_color(ink)
            .bg(theme.tab_bar)
            .items_center()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_1()
                    .items_center()
                    .child(
                        Button::new("res-refresh-active")
                            .outline()
                            .xsmall()
                            .border_1()
                            .border_color(ink)
                            .disabled(!can_refresh || active_refreshing)
                            .icon(Icon::empty().path("icons/refresh-cw.svg"))
                            .label(if active_refreshing {
                                "Refreshing…"
                            } else {
                                "Refresh"
                            })
                            .tooltip("Re-run SQL query for the active result tab")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.refresh_tab_by_id(active_id, window, cx);
                            })),
                    )
                    .child(
                        Button::new("res-copy-active")
                            .outline()
                            .xsmall()
                            .border_1()
                            .border_color(ink)
                            .disabled(!has_selection)
                            .icon(Icon::empty().path("icons/copy.svg"))
                            .label(copy_label)
                            .tooltip("Copy selected cell or range (⌘C) • Shift+Click for range • Double-click cell to inspect")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.copy_active_selection(cx);
                            })),
                    )
                    .child(
                        Button::new("res-export-active")
                            .outline()
                            .xsmall()
                            .border_1()
                            .border_color(ink)
                            .disabled(!can_export)
                            .icon(Icon::empty().path("icons/file-text.svg"))
                            .label("Export")
                            .tooltip(
                                "Export or Copy Result Set (CSV, SQL INSERT, Multi-Row INSERT, JSON, Excel .xlsx, Markdown…)",
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.export_tab_by_id(active_id, window, cx);
                            })),
                    ),
            )
            .when(show_scroll_arrows, |d| {
                d.child(
                    Button::new("res-tabs-scroll-left")
                        .ghost()
                        .xsmall()
                        .flex_shrink_0()
                        .label("‹")
                        .tooltip("Scroll result tabs left")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.nudge_tabs_scroll(220.0);
                            cx.notify();
                        })),
                )
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .on_scroll(cx.listener(|this, ev: &gpui::ScrollEvent, _, cx| {
                        let delta = ev.delta.pixel_delta(px(20.0));
                        let dx = if f32::from(delta.x).abs() > 0.1 {
                            f32::from(delta.x)
                        } else {
                            f32::from(delta.y)
                        };
                        if dx.abs() > 0.1 {
                            this.nudge_tabs_scroll(dx);
                            cx.notify();
                        }
                    }))
                    .child(
                        h_flex()
                            .id("rudmes-results-tabs-scroll")
                            .w_full()
                            .overflow_x_scroll()
                            .track_scroll(&self.tabs_scroll_handle)
                            .gap_1()
                            .items_center()
                            .children(tab_items),
                    )
                    .child(ScrollableMask::new(
                        Axis::Horizontal,
                        &self.tabs_scroll_handle,
                    )),
            )
            .when(show_scroll_arrows, |d| {
                d.child(
                    Button::new("res-tabs-scroll-right")
                        .ghost()
                        .xsmall()
                        .flex_shrink_0()
                        .label("›")
                        .tooltip("Scroll result tabs right")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.nudge_tabs_scroll(-220.0);
                            cx.notify();
                        })),
                )
            })
            .child(
                h_flex()
                    .flex_shrink_0()
                    .pl_1p5()
                    .border_l_1()
                    .border_color(theme.border)
                    .gap_1p5()
                    .items_center()
                    .child(
                        Button::new("res-rename-active")
                            .xsmall()
                            .ghost()
                            .label("Rename")
                            .tooltip("Rename active result tab")
                            .on_click(cx.listener({
                                let active_title = active_title.clone();
                                move |this, _, window, cx| {
                                    this.open_rename_dialog(
                                        active_id,
                                        active_title.clone(),
                                        window,
                                        cx,
                                    );
                                }
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_family(mono.clone())
                            .font_features(tabular_nums())
                            .text_color(theme.muted_foreground)
                            .child(match active_affected {
                                Some(n) => format!("{n} affected • exec {active_exec_ms:.1} ms"),
                                None => format!(
                                    "{} rows • exec {active_exec_ms:.1} ms • fetch {active_fetch_ms:.1} ms",
                                    rows_arc.len(),
                                ),
                            }),
                    ),
            );

        if let Some(err_msg) = active_error {
            let jump_cb = self.on_jump_error.clone();
            let retry_cb = self.on_retry_longer.clone();
            let msg_copy = err_msg.clone();
            let err_copy_btn = err_msg.clone();
            let next_timeout = active_timed_out_secs.map_or(120u64, |s| {
                let doubled = s.saturating_mul(2).max(90);
                if doubled > 300 { 0 } else { doubled }
            });
            let retry_label = if next_timeout == 0 {
                "Retry (No Timeout)".to_string()
            } else {
                format!("Retry ({next_timeout}s)")
            };

            return v_flex()
                .size_full()
                .bg(theme.sidebar)
                .child(tab_strip)
                .when_some(executing_banner, |v, b| v.child(b))
                .child(
                    h_flex()
                        .m_3()
                        .p_3()
                        .rounded(px(4.0))
                        .border_2()
                        .border_color(if active_timed_out {
                            theme.warning
                        } else {
                            theme.danger
                        })
                        .bg(theme.background)
                        .shadow(brutal_shadow(is_dark, 3.0))
                        .gap_2p5()
                        .items_center()
                        .child(
                            Icon::empty()
                                .path(if active_timed_out {
                                    "icons/triangle-alert.svg"
                                } else {
                                    "icons/circle-x.svg"
                                })
                                .small()
                                .text_color(if active_timed_out {
                                    theme.warning
                                } else {
                                    theme.danger
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .font_family(mono)
                                .text_color(if active_timed_out {
                                    theme.foreground
                                } else {
                                    theme.danger
                                })
                                .child(err_msg),
                        )
                        .when(
                            active_timed_out && retry_cb.is_some() && active_ds_for_retry.is_some(),
                            |this| {
                                let cb_r = retry_cb.clone();
                                let sql_r = active_sql_for_retry.clone();
                                let ds_r = active_ds_for_retry.clone();
                                let params_r = active_params_for_retry.clone();
                                this.child(
                                    Button::new("res-retry-longer")
                                        .primary()
                                        .xsmall()
                                        .border_1()
                                        .border_color(ink)
                                        .icon(Icon::empty().path("icons/refresh-cw.svg"))
                                        .label(retry_label)
                                        .on_click(move |_, window, cx| {
                                            if let Some(cb) = &cb_r {
                                                cb(
                                                    active_id,
                                                    sql_r.clone(),
                                                    ds_r.clone(),
                                                    params_r.clone(),
                                                    next_timeout,
                                                    window,
                                                    cx,
                                                );
                                            }
                                        }),
                                )
                            },
                        )
                        .child(
                            Button::new("res-copy-err")
                                .outline()
                                .xsmall()
                                .icon(Icon::empty().path("icons/copy.svg"))
                                .label("Copy Error")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.write_clipboard_with_notice(
                                        err_copy_btn.clone(),
                                        "Copied error",
                                        cx,
                                    );
                                })),
                        )
                        .when_some(active_error_loc, |this, l| {
                            this.child(
                                Button::new("res-jump-err")
                                    .outline()
                                    .xsmall()
                                    .label(format!("Jump to {}:{}", l.line, l.column))
                                    .on_click(move |_, window, cx| {
                                        if let Some(cb) = &jump_cb {
                                            cb(
                                                active_source_tab.clone(),
                                                l.line,
                                                l.column,
                                                msg_copy.clone(),
                                                window,
                                                cx,
                                            );
                                        }
                                    }),
                            )
                        }),
                )
                .into_any_element();
        }

        if cols_arc.is_empty() {
            return v_flex()
                .size_full()
                .bg(theme.sidebar)
                .child(tab_strip)
                .when_some(executing_banner, |v, b| v.child(b))
                .child(
                    div()
                        .p_4()
                        .text_xs()
                        .text_color(theme.success)
                        .child(format!(
                            "Statement executed successfully ({} rows affected).",
                            active_affected.unwrap_or(0)
                        )),
                )
                .into_any_element();
        }

        let col_count = cols_arc.len();
        let row_count = rows_arc.len();
        let total_w: f32 = widths_arc.iter().sum::<f32>().max(120.0);
        let border = theme.border;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let surface_alt = theme.muted;
        let sel_border = theme.primary;
        let sel_bg = theme.primary.opacity(if is_dark { 0.22 } else { 0.16 });
        let selection_snap = self.selection;

        let header = h_flex()
            .w_full()
            .h(px(24.0))
            .bg(theme.tab_bar)
            .border_b_1()
            .border_color(border)
            .font_family(mono.clone())
            .text_xs()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(fg)
            .children(cols_arc.iter().enumerate().map(|(c_ix, c)| {
                let cw = widths_arc.get(c_ix).copied().unwrap_or(140.0);
                let col_name_copy = c.clone();
                let weak_hdr = weak_self.clone();
                div()
                    .id(SharedString::from(format!("res-hdr-{c_ix}")))
                    .min_w(px(cw))
                    .flex_basis(px(cw))
                    .flex_grow(cw)
                    .flex_shrink_0()
                    .overflow_hidden()
                    .px_2()
                    .cursor_pointer()
                    .hover(|s| s.bg(surface_alt))
                    .when(c_ix + 1 < col_count, |d| {
                        d.border_r_1().border_color(border)
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_column(c_ix, window, cx);
                    }))
                    .context_menu(move |menu, _, _| {
                        let w_sel = weak_hdr.clone();
                        let w_in = weak_hdr.clone();
                        let w_name = weak_hdr.clone();
                        let cname = col_name_copy.clone();
                        menu.label(col_name_copy.clone())
                            .item(PopupMenuItem::new("Select Entire Column").on_click(
                                move |_, window, cx| {
                                    let _ = w_sel.update(cx, |this, cx| {
                                        this.select_column(c_ix, window, cx);
                                    });
                                },
                            ))
                            .item(
                                PopupMenuItem::new("Copy Column Name")
                                    .icon(Icon::empty().path("icons/copy.svg"))
                                    .on_click(move |_, _, cx| {
                                        let _ = w_name.update(cx, |this, cx| {
                                            this.write_clipboard_with_notice(
                                                cname.clone(),
                                                "Copied column name",
                                                cx,
                                            );
                                        });
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("Copy Column as SQL IN (…)")
                                    .icon(Icon::empty().path("icons/code.svg"))
                                    .on_click(move |_, _, cx| {
                                        let _ = w_in.update(cx, |this, cx| {
                                            this.copy_column_sql_in(c_ix, cx);
                                        });
                                    }),
                            )
                    })
                    .truncate()
                    .child(c.clone())
            }));

        let cols_for_list = Arc::clone(&cols_arc);
        let rows_for_list = Arc::clone(&rows_arc);
        let widths_for_list = Arc::clone(&widths_arc);
        let weak_rows = weak_self.clone();

        let list = uniform_list(
            "rudmes-results-rows",
            row_count,
            cx.processor(move |_this, range: std::ops::Range<usize>, _window, _cx| {
                range
                    .map(|r_ix| {
                        let Some(row) = rows_for_list.get(r_ix) else {
                            return div().h(px(22.0)).into_any_element();
                        };
                        render_result_row(
                            r_ix,
                            row,
                            &cols_for_list,
                            &widths_for_list,
                            &mono,
                            border,
                            fg,
                            muted,
                            surface_alt,
                            sel_bg,
                            sel_border,
                            selection_snap,
                            &weak_rows,
                        )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll_handle)
        .size_full();

        v_flex()
            .id("rudmes-results-panel-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .size_full()
            .bg(theme.sidebar)
            .child(tab_strip)
            .when_some(executing_banner, |v, b| v.child(b))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        div()
                            .id("rudmes-results-hscroll")
                            .size_full()
                            .overflow_x_scroll()
                            .track_scroll(&self.h_scroll_handle)
                            .child(
                                v_flex()
                                    .h_full()
                                    .w_full()
                                    .min_w(px(total_w))
                                    .child(header)
                                    .child(div().flex_1().min_h_0().w_full().child(list)),
                            ),
                    )
                    .child(ScrollableMask::new(Axis::Horizontal, &self.h_scroll_handle))
                    .child(Scrollbar::horizontal(&self.h_scroll_handle))
                    .child(Scrollbar::vertical(&self.scroll_handle)),
            )
            .into_any_element()
    }
}

#[allow(clippy::too_many_arguments)]
fn render_result_row(
    r_ix: usize,
    row: &[String],
    cols: &[String],
    col_widths: &[f32],
    mono: &SharedString,
    border: gpui::Hsla,
    fg: gpui::Hsla,
    muted: gpui::Hsla,
    surface_alt: gpui::Hsla,
    sel_bg: gpui::Hsla,
    sel_border: gpui::Hsla,
    selection: Option<CellSelection>,
    weak: &gpui::WeakEntity<ResultsPanel>,
) -> gpui::AnyElement {
    let col_count = cols.len();
    h_flex()
        .id(SharedString::from(format!("res-r-{r_ix}")))
        .h(px(22.0))
        .w_full()
        .border_b_1()
        .border_color(border)
        .when(r_ix % 2 == 1, |s| s.bg(surface_alt))
        .font_family(mono.clone())
        .font_features(tabular_nums())
        .text_xs()
        .children((0..col_count).map(|c_ix| {
            let cell = row.get(c_ix).map(String::as_str).unwrap_or("NULL");
            let is_null = cell == "NULL";
            let cw = col_widths.get(c_ix).copied().unwrap_or(140.0);
            let is_selected = selection.is_some_and(|s| s.contains(r_ix, c_ix));
            let is_focus = selection.is_some_and(|s| s.focus == (r_ix, c_ix));
            let has_multi_sel = selection.is_some_and(|s| !s.is_single() && s.contains(r_ix, c_ix));
            let col_name = cols
                .get(c_ix)
                .cloned()
                .unwrap_or_else(|| format!("col_{c_ix}"));
            let w_click = weak.clone();
            let w_menu = weak.clone();

            div()
                .id(SharedString::from(format!("res-c-{r_ix}-{c_ix}")))
                .min_w(px(cw))
                .flex_basis(px(cw))
                .flex_grow(cw)
                .flex_shrink_0()
                .h_full()
                .flex()
                .items_center()
                .overflow_hidden()
                .px_2()
                .cursor_pointer()
                .when(is_selected, |d| d.bg(sel_bg))
                .when(is_focus, |d| d.border_1().border_color(sel_border))
                .when(!is_focus && c_ix + 1 < col_count, |d| {
                    d.border_r_1().border_color(border)
                })
                .on_click(move |ev: &gpui::ClickEvent, window, cx| {
                    let shift = ev.modifiers().shift;
                    let is_double = ev.click_count() >= 2;
                    let _ = w_click.update(cx, |this, cx| {
                        this.select_cell(r_ix, c_ix, shift, window, cx);
                        if is_double {
                            this.open_cell_inspector(r_ix, c_ix, window, cx);
                        }
                    });
                })
                .context_menu(move |menu, _, _| {
                    let w_val = w_menu.clone();
                    let w_tsv = w_menu.clone();
                    let w_csv = w_menu.clone();
                    let w_json = w_menu.clone();
                    let w_in = w_menu.clone();
                    let w_cname = w_menu.clone();
                    let w_insp = w_menu.clone();
                    let cname = col_name.clone();
                    menu.label(format!("{col_name} [row {}]", r_ix + 1))
                        .item(
                            PopupMenuItem::new("Copy Value (⌘C)")
                                .icon(Icon::empty().path("icons/copy.svg"))
                                .on_click(move |_, _, cx| {
                                    let _ = w_val.update(cx, |this, cx| {
                                        this.copy_cell_value(r_ix, c_ix, cx);
                                    });
                                }),
                        )
                        .when(has_multi_sel, |m| {
                            m.item(
                                PopupMenuItem::new("Copy Selected Range (TSV)")
                                    .icon(Icon::empty().path("icons/copy.svg"))
                                    .on_click(move |_, _, cx| {
                                        let _ = w_tsv.update(cx, |this, cx| {
                                            this.copy_active_selection(cx);
                                        });
                                    }),
                            )
                        })
                        .item(
                            PopupMenuItem::new("Inspect / Select Full Value…")
                                .icon(Icon::empty().path("icons/eye.svg"))
                                .on_click(move |_, window, cx| {
                                    let w = w_insp.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = w.update(cx, |this, cx| {
                                            this.open_cell_inspector(r_ix, c_ix, window, cx);
                                        });
                                    });
                                }),
                        )
                        .separator()
                        .item(
                            PopupMenuItem::new("Copy Row as CSV")
                                .icon(Icon::empty().path("icons/file-text.svg"))
                                .on_click(move |_, _, cx| {
                                    let _ = w_csv.update(cx, |this, cx| {
                                        this.copy_row_csv(r_ix, cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new("Copy Row as JSON")
                                .icon(Icon::empty().path("icons/code.svg"))
                                .on_click(move |_, _, cx| {
                                    let _ = w_json.update(cx, |this, cx| {
                                        this.copy_row_json(r_ix, cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new("Copy Column as SQL IN (…)")
                                .icon(Icon::empty().path("icons/code.svg"))
                                .on_click(move |_, _, cx| {
                                    let _ = w_in.update(cx, |this, cx| {
                                        this.copy_column_sql_in(c_ix, cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new("Copy Column Name").on_click(move |_, _, cx| {
                                let _ = w_cname.update(cx, |this, cx| {
                                    this.write_clipboard_with_notice(
                                        cname.clone(),
                                        "Copied column name",
                                        cx,
                                    );
                                });
                            }),
                        )
                })
                .child(
                    div()
                        .w_full()
                        .truncate()
                        .text_color(if is_null { muted } else { fg })
                        .child(cell.to_string()),
                )
        }))
        .into_any_element()
}

fn cell_text(rows: &[Vec<String>], row: usize, col: usize) -> &str {
    rows.get(row)
        .and_then(|r| r.get(col))
        .map(String::as_str)
        .unwrap_or("NULL")
}

/// Formats a rectangular [`CellSelection`] as exact raw text (single cell) or
/// TSV (Tab-Separated Values, Excel/Sheets/DataGrip clipboard standard) for ranges.
#[must_use]
pub fn format_selection_tsv(rows: &[Vec<String>], sel: CellSelection) -> String {
    let (r0, r1, c0, c1) = sel.bounds();
    if rows.is_empty() || r0 >= rows.len() {
        return String::new();
    }
    let last_r = r1.min(rows.len() - 1);
    if r0 == last_r && c0 == c1 {
        return cell_text(rows, r0, c0).to_string();
    }
    let mut lines = Vec::with_capacity(last_r - r0 + 1);
    for r in r0..=last_r {
        let mut cells = Vec::with_capacity(c1 - c0 + 1);
        for c in c0..=c1 {
            cells.push(cell_text(rows, r, c));
        }
        lines.push(cells.join("\t"));
    }
    lines.join("\n")
}

/// Formats a single row as RFC-4180 CSV.
#[must_use]
pub fn format_row_csv(row: &[String], col_count: usize) -> String {
    (0..col_count)
        .map(|c_ix| {
            let v = row.get(c_ix).map(String::as_str).unwrap_or("");
            if v.contains([',', '"', '\n', '\r']) {
                format!("\"{}\"", v.replace('"', "\"\""))
            } else {
                v.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// Formats a single row as a JSON object mapping column name → typed JSON value.
#[must_use]
pub fn format_row_json(columns: &[String], row: &[String]) -> String {
    let mut map = serde_json::Map::with_capacity(columns.len());
    for (c_ix, col) in columns.iter().enumerate() {
        let raw = row.get(c_ix).map(String::as_str).unwrap_or("NULL");
        let jval = match parse_result_cell(raw) {
            SqlValue::Null => serde_json::Value::Null,
            SqlValue::Bool(b) => serde_json::Value::Bool(b),
            SqlValue::I64(n) => serde_json::Value::Number(n.into()),
            SqlValue::F64(f) => serde_json::Number::from_f64(f).map_or_else(
                || serde_json::Value::String(raw.to_string()),
                serde_json::Value::Number,
            ),
            _ => serde_json::Value::String(raw.to_string()),
        };
        map.insert(col.clone(), jval);
    }
    serde_json::to_string_pretty(&serde_json::Value::Object(map)).unwrap_or_default()
}

/// Formats non-NULL column values across `row_range` as a SQL `IN (...)` tuple.
#[must_use]
pub fn format_column_sql_in(
    rows: &[Vec<String>],
    col_ix: usize,
    row_range: std::ops::RangeInclusive<usize>,
) -> String {
    let mut literals = Vec::new();
    for r in row_range {
        let raw = cell_text(rows, r, col_ix);
        match parse_result_cell(raw) {
            SqlValue::Null => continue,
            SqlValue::I64(n) => literals.push(n.to_string()),
            SqlValue::F64(f) => literals.push(f.to_string()),
            SqlValue::Bool(b) => literals.push(if b { "TRUE" } else { "FALSE" }.to_string()),
            _ => literals.push(format!("'{}'", raw.replace('\'', "''"))),
        }
    }
    format!("({})", literals.join(", "))
}

/// Computes compact proportional minimum column widths from headers and the first 40 rows.
///
/// When total width fits inside the viewport, GPUI flex-grow distributes remaining width
/// proportionally across all columns so there is never an awkward trailing gap.
/// When total width exceeds the viewport, horizontal scrolling activates cleanly.
fn compute_result_col_widths(cols: &[String], rows: &[Vec<String>]) -> Vec<f32> {
    let mut max_chars: Vec<usize> = cols.iter().map(|c| c.chars().count()).collect();
    for row in rows.iter().take(40) {
        for (c_ix, cell) in row.iter().enumerate() {
            if let Some(slot) = max_chars.get_mut(c_ix) {
                let len = cell.chars().count().min(36);
                if len > *slot {
                    *slot = len;
                }
            }
        }
    }
    max_chars
        .into_iter()
        .map(|n| ((n as f32) * 7.8 + 26.0).clamp(84.0, 260.0))
        .collect()
}

/// Converts a [`ResultTab`] snapshot into a typed [`ChunkedColumnStore`] on demand for
/// DataGrip-style export (`CSV`, `SQL INSERT`, `Multi-Row INSERT`, `JSON`, `Excel .xlsx`, etc.).
#[must_use]
pub fn result_tab_to_store(tab: &ResultTab) -> ChunkedColumnStore {
    columns_rows_to_store(&tab.columns, &tab.rows)
}

fn columns_rows_to_store(columns: &[String], rows: &[Vec<String>]) -> ChunkedColumnStore {
    let metas: Vec<ColumnMeta> = columns
        .iter()
        .enumerate()
        .map(|(ix, name)| ColumnMeta {
            name: name.clone(),
            data_type: "TEXT".to_string(),
            nullable: true,
            primary_key: false,
            ordinal: ix as u32,
            comment: None,
            is_generated: false,
        })
        .collect();
    let mut store = ChunkedColumnStore::new(metas);
    let col_count = columns.len();
    let parsed_rows: Vec<Vec<SqlValue>> = rows
        .iter()
        .map(|row| {
            (0..col_count)
                .map(|c_ix| {
                    row.get(c_ix)
                        .map_or(SqlValue::Null, |cell| parse_result_cell(cell))
                })
                .collect()
        })
        .collect();
    store.push_rows(&parsed_rows);
    store
}

fn parse_result_cell(cell: &str) -> SqlValue {
    if cell == "NULL" {
        return SqlValue::Null;
    }
    if cell == "true" {
        return SqlValue::Bool(true);
    }
    if cell == "false" {
        return SqlValue::Bool(false);
    }
    // Preserve leading-zero codes (e.g. "00123") and phone numbers ("+62...") as text.
    let leading_zero_int = cell.len() > 1 && cell.starts_with('0') && !cell.starts_with("0.");
    let leading_neg_zero_int = cell.len() > 2 && cell.starts_with("-0") && !cell.starts_with("-0.");
    if !cell.starts_with('+') && !leading_zero_int && !leading_neg_zero_int {
        if let Ok(n) = cell.parse::<i64>() {
            return SqlValue::I64(n);
        }
        if cell.contains('.')
            && let Ok(f) = cell.parse::<f64>()
            && f.is_finite()
        {
            return SqlValue::F64(f);
        }
    }
    SqlValue::Text(cell.to_string())
}

/// Extracts the likely target table name from a SQL query (ignoring leading `--` comments)
/// so SQL `INSERT` exports and default export filenames pre-populate cleanly.
#[must_use]
pub fn infer_table_name_from_sql(sql: &str, fallback_title: &str) -> String {
    let stripped: String = sql
        .lines()
        .map(|line| line.split("--").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ");
    let tokens: Vec<&str> = stripped.split_whitespace().collect();
    if let Some(pos) = tokens.iter().position(|t| t.eq_ignore_ascii_case("FROM"))
        && let Some(tbl) = tokens.get(pos + 1)
    {
        let clean = tbl
            .trim_matches(|c: char| matches!(c, '`' | '"' | '[' | ']' | ';' | '(' | ')' | ','))
            .rsplit('.')
            .next()
            .unwrap_or("")
            .trim_matches(|c: char| matches!(c, '`' | '"' | '[' | ']'));
        if !clean.is_empty() && !clean.eq_ignore_ascii_case("SELECT") {
            return clean.to_string();
        }
    }
    let clean_fallback: String = fallback_title
        .trim_start_matches("SELECT ")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim_matches('_')
        .to_string();
    if clean_fallback.is_empty() {
        "query_result".to_string()
    } else {
        clean_fallback
    }
}

fn apply_close_other_tabs(
    tabs: &mut Vec<StoredResultTab>,
    active_ix: &mut usize,
    keep_tab_id: u64,
) {
    tabs.retain(|t| t.id == keep_tab_id || t.pinned);
    *active_ix = tabs
        .iter()
        .position(|t| t.id == keep_tab_id)
        .unwrap_or_else(|| tabs.len().saturating_sub(1));
}

fn apply_close_tabs_to_right(
    tabs: &mut Vec<StoredResultTab>,
    active_ix: &mut usize,
    anchor_tab_id: u64,
) {
    let Some(anchor_pos) = tabs.iter().position(|t| t.id == anchor_tab_id) else {
        return;
    };
    let mut kept = Vec::with_capacity(tabs.len());
    for (ix, tab) in tabs.drain(..).enumerate() {
        if ix <= anchor_pos || tab.pinned {
            kept.push(tab);
        }
    }
    *tabs = kept;
    if *active_ix >= tabs.len() {
        *active_ix = tabs.len().saturating_sub(1);
    }
}

fn apply_close_unpinned_tabs(tabs: &mut Vec<StoredResultTab>, active_ix: &mut usize) {
    tabs.retain(|t| t.pinned);
    if *active_ix >= tabs.len() {
        *active_ix = tabs.len().saturating_sub(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tab(id: u64, pinned: bool) -> StoredResultTab {
        StoredResultTab::from_tab(ResultTab {
            id,
            title: format!("Tab {id}"),
            pinned,
            sql_preview: format!("SELECT {id}"),
            data_source: None,
            bound_params: Vec::new(),
            refreshing: false,
            columns: vec!["x".into()],
            rows: vec![vec![id.to_string()]],
            affected_rows: None,
            exec_ms: 1.0,
            fetch_ms: 0.1,
            error: None,
            error_location: None,
            timed_out: false,
            timed_out_secs: None,
            source_tab_id: None,
        })
    }

    #[test]
    fn closes_other_right_and_unpinned_tabs_respecting_pins() {
        let mut tabs = vec![
            sample_tab(1, true),
            sample_tab(2, false),
            sample_tab(3, false),
            sample_tab(4, false),
        ];
        let mut active_ix = 3;

        apply_close_tabs_to_right(&mut tabs, &mut active_ix, 2);
        let ids: Vec<u64> = tabs.iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![1, 2]);
        assert_eq!(active_ix, 1);

        tabs.push(sample_tab(5, false));
        apply_close_other_tabs(&mut tabs, &mut active_ix, 5);
        let ids: Vec<u64> = tabs.iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![1, 5]);
        assert_eq!(active_ix, 1);

        apply_close_unpinned_tabs(&mut tabs, &mut active_ix);
        let ids: Vec<u64> = tabs.iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![1]);
        assert_eq!(active_ix, 0);
    }

    #[test]
    fn formats_selection_tsv_csv_json_and_sql_in_accurately() {
        let cols = vec!["id".into(), "code".into(), "name".into()];
        let rows = vec![
            vec!["42".into(), "00123".into(), "Alpha, Inc".into()],
            vec!["43".into(), "00456".into(), "O'Brien".into()],
            vec!["NULL".into(), "00789".into(), "Beta".into()],
        ];

        assert_eq!(
            format_selection_tsv(&rows, CellSelection::single(0, 1)),
            "00123"
        );
        assert_eq!(
            format_selection_tsv(
                &rows,
                CellSelection {
                    anchor: (1, 1),
                    focus: (0, 0),
                }
            ),
            "42\t00123\n43\t00456"
        );
        assert_eq!(format_row_csv(&rows[0], 3), "42,00123,\"Alpha, Inc\"");
        let json = format_row_json(&cols, &rows[0]);
        assert!(json.contains("\"id\": 42"));
        assert!(json.contains("\"code\": \"00123\""));
        assert_eq!(format_column_sql_in(&rows, 0, 0..=2), "(42, 43)");
        assert_eq!(
            format_column_sql_in(&rows, 1, 0..=2),
            "('00123', '00456', '00789')"
        );
        assert_eq!(
            format_column_sql_in(&rows, 2, 0..=1),
            "('Alpha, Inc', 'O''Brien')"
        );
    }

    #[test]
    fn infers_table_name_through_sql_comments_and_schema_prefix() {
        assert_eq!(
            infer_table_name_from_sql(
                "-- create select query\nSELECT * FROM `fnb_pos`.`tr_saleshead` LIMIT 25;",
                "-- create select query"
            ),
            "tr_saleshead"
        );
        assert_eq!(
            infer_table_name_from_sql("SELECT 1 + 1", "Result"),
            "Result"
        );
    }

    #[test]
    fn converts_result_tab_preserving_numbers_nulls_and_leading_zero_codes() {
        let tab = ResultTab {
            id: 1,
            title: "SELECT tr_saleshead".into(),
            pinned: false,
            sql_preview: "SELECT ID, salesNum, qty, note FROM tr_saleshead".into(),
            data_source: None,
            bound_params: Vec::new(),
            refreshing: false,
            columns: vec![
                "ID".into(),
                "salesNum".into(),
                "code".into(),
                "qty".into(),
                "note".into(),
            ],
            rows: vec![vec![
                "42".into(),
                "SPKP169656719796".into(),
                "00123".into(),
                "12.50".into(),
                "NULL".into(),
            ]],
            affected_rows: None,
            exec_ms: 1.0,
            fetch_ms: 0.2,
            error: None,
            error_location: None,
            timed_out: false,
            timed_out_secs: None,
            source_tab_id: None,
        };
        let store = result_tab_to_store(&tab);
        assert_eq!(store.row_count(), 1);
        assert_eq!(store.cell_as_f64(0, 0), Some(42.0));
        assert!(store.cell_as_f64(0, 1).is_none());
        // Leading-zero code must stay text, not numeric 123.
        assert!(store.cell_as_f64(0, 2).is_none());
        assert_eq!(store.cell_display(0, 2), "00123");
        assert_eq!(store.cell_as_f64(0, 3), Some(12.5));
        assert!(store.is_null(0, 4));

        let sql_out = rudmes_io::extract_text(
            &store,
            &[],
            rudmes_io::ExtractorFormat::SqlInsert,
            "tr_saleshead",
            DialectId::MySql,
            &rudmes_io::CsvOptions::default(),
        );
        assert!(sql_out.contains("INSERT INTO `tr_saleshead`"));
        assert!(sql_out.contains("VALUES (42, 'SPKP169656719796', '00123', 12.5, NULL);"));
    }
}
