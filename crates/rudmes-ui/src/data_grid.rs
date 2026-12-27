//! 120 FPS Virtualized Data Grid Panel (`P3-02`–`P3-18`, `P3-20`–`P3-22`)
//! backed by `Arc<ChunkedColumnStore>` for < 140 MB RSS on 100k×20 rows and
//! deterministic OS memory reclamation on tab close.

use crate::actions::ColumnsList;
use crate::grid_dialogs::{
    ColumnAction, open_cell_edit_dialog, open_columns_list_dialog, open_compare_cells_dialog,
    open_dml_preview_dialog, open_fk_jumps_dialog, open_query_preview_dialog,
};
use crate::phase5_dialogs::{open_export_dialog, open_grants_dialog, open_modify_table_dialog};
use crate::phase6_dialogs::{open_chart_dialog, open_erd_dialog};
use crate::theme::{brutal_ink, tabular_nums};
use gpui::{
    AnyElement, App, AppContext as _, Axis, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled, Subscription, UniformListScrollHandle, Window, div,
    hsla, prelude::FluentBuilder as _, px, uniform_list,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::dock::{BasePanel, Panel, PanelEvent};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::scroll::{ScrollableMask, Scrollbar};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Icon, Selectable as _, Sizable as _, h_flex, v_flex};
use rudmes_core::{DataSourceConfig, DialectId, SqlValue};
use rudmes_grid::{
    CellPatch, ChunkedColumnStore, ColumnLayout, ColumnStats, DataQuerySpec, GridViewMode,
    HeatmapMode, LocalFilter, PAGE_SIZE_PRESETS, RowStatus, SelectionAggregates, SortDir, SortSpec,
    StagedMutationTracker, aggregate_selection, compute_column_stats, heatmap_intensity,
    project_rows, resolve_referenced_jumps, resolve_referencing_jumps,
};
use rudmes_storage::CatalogStore;
use std::rc::Rc;
use std::sync::Arc;

/// Snapshot sent to the Right Dock `ValueEditorPanel` when a cell is selected.
#[derive(Debug, Clone)]
pub struct SelectedCellInfo {
    pub row: usize,
    pub col: usize,
    pub column_name: String,
    pub data_type: String,
    pub display_value: String,
    pub raw_bytes: Option<Vec<u8>>,
    pub is_truncated: bool,
    pub is_null: bool,
}

/// Source backing a [`DataGridPanel`] tab.
#[derive(Debug, Clone)]
pub enum GridSource {
    Table {
        ds: DataSourceConfig,
        object_id: Option<i64>,
        spec: DataQuerySpec,
    },
    Query {
        ds: DataSourceConfig,
        sql: String,
    },
    LocalFile {
        path: String,
    },
}

pub type ReloadGridCb = Rc<dyn Fn(DataSourceConfig, String, bool, &mut Window, &mut App)>;
pub type SubmitDmlCb = Rc<dyn Fn(DataSourceConfig, Vec<String>, &mut Window, &mut App)>;
pub type OpenInConsoleCb = Rc<dyn Fn(Option<DataSourceConfig>, String, &mut Window, &mut App)>;
pub type OpenFkTableCb = Rc<dyn Fn(DataSourceConfig, String, String, &mut Window, &mut App)>;
pub type CellInspectCb = Rc<dyn Fn(SelectedCellInfo, ColumnStats, &mut Window, &mut App)>;
pub type ReclaimMemCb = Arc<dyn Fn() + Send + Sync>;

/// Callback bundle injected by [`crate::WorkspaceShell`].
#[derive(Clone, Default)]
pub struct DataGridCallbacks {
    pub on_reload: Option<ReloadGridCb>,
    pub on_submit_dml: Option<SubmitDmlCb>,
    pub on_open_console: Option<OpenInConsoleCb>,
    pub on_open_fk: Option<OpenFkTableCb>,
    pub on_inspect_cell: Option<CellInspectCb>,
    pub on_reclaim_memory: Option<ReclaimMemCb>,
}

impl std::fmt::Debug for DataGridCallbacks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DataGridCallbacks").finish_non_exhaustive()
    }
}

/// Dockable 120 FPS virtualized grid backed by `Arc<ChunkedColumnStore>`.
pub struct DataGridPanel {
    focus_handle: FocusHandle,
    tab_id: String,
    title: SharedString,
    source: GridSource,
    store: Arc<ChunkedColumnStore>,
    layout: ColumnLayout,
    view_mode: GridViewMode,
    heatmap: HeatmapMode,
    filter_bar_open: bool,
    filter: LocalFilter,
    sorts: Vec<SortSpec>,
    projected_rows: Vec<usize>,
    col_bounds: Vec<Option<(f64, f64)>>,
    mutations: StagedMutationTracker,
    selected_anchor: Option<(usize, usize)>,
    selected_end: Option<(usize, usize)>,
    where_input: Entity<InputState>,
    order_input: Entity<InputState>,
    find_input: Entity<InputState>,
    goto_input: Entity<InputState>,
    catalog: Option<CatalogStore>,
    scroll_handle: UniformListScrollHandle,
    h_scroll_handle: ScrollHandle,
    callbacks: DataGridCallbacks,
    _subs: Vec<Subscription>,
}

impl std::fmt::Debug for DataGridPanel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DataGridPanel")
            .field("tab_id", &self.tab_id)
            .field("rows", &self.store.row_count())
            .field("dirty", &self.mutations.is_dirty())
            .finish_non_exhaustive()
    }
}

impl DataGridPanel {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        tab_id: String,
        title: String,
        source: GridSource,
        store: Arc<ChunkedColumnStore>,
        catalog: Option<CatalogStore>,
        callbacks: DataGridCallbacks,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (init_where, init_order) = match &source {
            GridSource::Table { spec, .. } => {
                (spec.where_clause.clone(), spec.order_by_clause.clone())
            }
            _ => (String::new(), String::new()),
        };

        let where_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("WHERE filter…")
                .default_value(init_where)
        });
        let order_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("ORDER BY…")
                .default_value(init_order)
        });
        let find_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Find in grid (local)…"));
        let goto_input = cx.new(|cx| InputState::new(window, cx).placeholder("Row #"));

        let subs = vec![cx.subscribe(&find_input, |this, inp, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.filter.col = None;
                this.filter.exact_value = None;
                this.filter.query = inp.read(cx).value().to_string();
                this.recompute_projection();
                cx.notify();
            }
        })];

        let layout = ColumnLayout::from_col_count(store.col_count());
        let mut panel = Self {
            focus_handle: cx.focus_handle(),
            tab_id,
            title: SharedString::from(title),
            source,
            store,
            layout,
            view_mode: GridViewMode::Table,
            heatmap: HeatmapMode::Off,
            filter_bar_open: false,
            filter: LocalFilter::default(),
            sorts: Vec::new(),
            projected_rows: Vec::new(),
            col_bounds: Vec::new(),
            mutations: StagedMutationTracker::new(),
            selected_anchor: None,
            selected_end: None,
            where_input,
            order_input,
            find_input,
            goto_input,
            catalog,
            scroll_handle: UniformListScrollHandle::new(),
            h_scroll_handle: ScrollHandle::new(),
            callbacks,
            _subs: subs,
        };
        panel.recompute_projection();
        panel.recompute_col_bounds();
        panel
    }

    #[must_use]
    pub fn tab_id(&self) -> &str {
        &self.tab_id
    }

    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.mutations.is_dirty()
    }

    #[must_use]
    pub fn approx_heap_bytes(&self) -> usize {
        self.store.approx_heap_bytes()
    }

    /// Replaces the backing store after a server reload / page turn / count fetch.
    pub fn replace_store(&mut self, store: Arc<ChunkedColumnStore>, cx: &mut Context<Self>) {
        self.store = store;
        self.layout = ColumnLayout::from_col_count(self.store.col_count());
        self.mutations.clear_committed();
        self.selected_anchor = None;
        self.selected_end = None;
        self.recompute_projection();
        self.recompute_col_bounds();
        cx.notify();
    }

    /// Applies an edit coming back from the Right Dock `ValueEditorPanel` (`P3-15`).
    pub fn apply_value_editor_edit(
        &mut self,
        row: usize,
        col: usize,
        new_value: String,
        cx: &mut Context<Self>,
    ) {
        let meta = self.store.columns().get(col).cloned();
        self.mutations.set_cell(
            row,
            col,
            meta.as_ref(),
            CellPatch::Value(SqlValue::Text(new_value)),
        );
        cx.notify();
    }

    /// Updates total row count after an on-demand `COUNT(*)` query (`P3-03`).
    pub fn set_total_rows(&mut self, total: u64, cx: &mut Context<Self>) {
        if let GridSource::Table { spec, .. } = &mut self.source {
            spec.page.total_rows = Some(total);
            cx.notify();
        }
    }

    fn recompute_projection(&mut self) {
        self.projected_rows = project_rows(&self.store, &self.filter, &self.sorts);
    }

    fn recompute_col_bounds(&mut self) {
        let mut bounds = Vec::with_capacity(self.store.col_count());
        for c in 0..self.store.col_count() {
            let mut min_v = f64::INFINITY;
            let mut max_v = f64::NEG_INFINITY;
            for &r in self.projected_rows.iter().take(10_000) {
                if let Some(v) = self.store.cell_as_f64(r, c) {
                    min_v = min_v.min(v);
                    max_v = max_v.max(v);
                }
            }
            if min_v.is_finite() && max_v.is_finite() {
                bounds.push(Some((min_v, max_v)));
            } else {
                bounds.push(None);
            }
        }
        self.col_bounds = bounds;
    }

    fn current_sql(&self) -> String {
        match &self.source {
            GridSource::Table { spec, .. } => spec.build_select_sql(),
            GridSource::Query { sql, .. } => sql.clone(),
            GridSource::LocalFile { path } => format!("-- Local file: {path}"),
        }
    }

    fn active_ds(&self) -> Option<DataSourceConfig> {
        match &self.source {
            GridSource::Table { ds, .. } | GridSource::Query { ds, .. } => Some(ds.clone()),
            GridSource::LocalFile { .. } => None,
        }
    }

    fn dialect(&self) -> DialectId {
        self.active_ds()
            .map_or(DialectId::GenericSql, |d| d.dialect)
    }

    fn selection_rect(&self) -> (Vec<usize>, Vec<usize>) {
        let Some((r0, c0)) = self.selected_anchor else {
            return (Vec::new(), Vec::new());
        };
        let (r1, c1) = self.selected_end.unwrap_or((r0, c0));
        let r_lo = r0.min(r1);
        let r_hi = r0.max(r1);
        let c_lo = c0.min(c1);
        let c_hi = c0.max(c1);
        let rows: Vec<usize> = self
            .projected_rows
            .iter()
            .enumerate()
            .filter_map(|(vis, &actual)| (r_lo..=r_hi).contains(&vis).then_some(actual))
            .collect();
        let vis_cols = self.layout.visible_columns();
        let cols: Vec<usize> = vis_cols
            .into_iter()
            .enumerate()
            .filter_map(|(pos, col)| (c_lo..=c_hi).contains(&pos).then_some(col))
            .collect();
        (rows, cols)
    }

    fn cell_display_effective(&self, actual_row: usize, col: usize) -> (String, bool, bool) {
        if let Some(patch) = self.mutations.staged_cell(actual_row, col) {
            return (patch.display(), matches!(patch, CellPatch::Null), false);
        }
        (
            self.store.cell_display(actual_row, col),
            self.store.is_null(actual_row, col),
            self.store.is_lob_truncated(actual_row, col),
        )
    }

    fn notify_inspector(&self, vis_row: usize, col: usize, window: &mut Window, cx: &mut App) {
        let Some(cb) = &self.callbacks.on_inspect_cell else {
            return;
        };
        let Some(&actual_row) = self.projected_rows.get(vis_row) else {
            return;
        };
        let meta = self.store.columns().get(col);
        let (display_value, is_null, is_truncated) = self.cell_display_effective(actual_row, col);
        let raw_bytes = self.store.cell_raw_bytes(actual_row, col);
        let stats = compute_column_stats(&self.store, &self.projected_rows, col);
        let info = SelectedCellInfo {
            row: actual_row,
            col,
            column_name: meta.map_or_else(|| format!("col_{col}"), |m| m.name.clone()),
            data_type: meta.map_or_else(|| "text".into(), |m| m.data_type.clone()),
            display_value,
            raw_bytes,
            is_truncated,
            is_null,
        };
        cb(info, stats, window, cx);
    }

    fn toggle_sort(&mut self, col: usize, cx: &mut Context<Self>) {
        if let Some(pos) = self.sorts.iter().position(|s| s.col == col) {
            match self.sorts[pos].dir {
                SortDir::Asc => self.sorts[pos].dir = SortDir::Desc,
                SortDir::Desc => {
                    self.sorts.remove(pos);
                }
            }
        } else {
            self.sorts.push(SortSpec {
                col,
                dir: SortDir::Asc,
            });
        }
        self.recompute_projection();
        cx.notify();
    }

    fn open_columns_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let vis = self.layout.visible_columns();
        let cols: Vec<(usize, String, String, bool)> = self
            .store
            .columns()
            .iter()
            .enumerate()
            .map(|(i, m)| (i, m.name.clone(), m.data_type.clone(), !vis.contains(&i)))
            .collect();
        let weak = cx.weak_entity();
        open_columns_list_dialog(
            cols,
            Rc::new(move |act, _w, cx| {
                let _ = weak.update(cx, |this, cx| match act {
                    ColumnAction::Pin(c) => {
                        this.layout.pin_column(c);
                        cx.notify();
                    }
                    ColumnAction::UnpinAll => {
                        this.layout.unpin_all();
                        cx.notify();
                    }
                    ColumnAction::ToggleHide(c) => {
                        if this.layout.visible_columns().contains(&c) {
                            this.layout.hide_column(c);
                        } else {
                            this.layout.show_all();
                        }
                        cx.notify();
                    }
                    ColumnAction::ShowAll => {
                        this.layout.show_all();
                        cx.notify();
                    }
                    ColumnAction::AutoFit(c) => {
                        this.layout.auto_fit_column(c, &this.store);
                        cx.notify();
                    }
                    ColumnAction::MoveLeft(c) => {
                        let visible = this.layout.visible_columns();
                        if let Some(pos) = visible.iter().position(|&v| v == c)
                            && pos > 0
                        {
                            this.layout.move_column(c, visible[pos - 1]);
                            cx.notify();
                        }
                    }
                    ColumnAction::CopyNames => {
                        let names = ColumnLayout::copy_column_names(
                            &this.store,
                            &this.layout.visible_columns(),
                        );
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(names));
                    }
                    ColumnAction::CopyNamesAndTypes => {
                        let names = ColumnLayout::copy_names_and_types(
                            &this.store,
                            &this.layout.visible_columns(),
                        );
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(names));
                    }
                });
            }),
            window,
            cx,
        );
    }

    fn open_edit_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((vis_row, vis_col_pos)) = self.selected_anchor else {
            return;
        };
        let Some(&actual_row) = self.projected_rows.get(vis_row) else {
            return;
        };
        let vis_cols = self.layout.visible_columns();
        let Some(&col) = vis_cols.get(vis_col_pos) else {
            return;
        };
        let Some(meta) = self.store.columns().get(col).cloned() else {
            return;
        };
        let (cur, is_null, _) = self.cell_display_effective(actual_row, col);
        let weak = cx.weak_entity();
        let weak_paste = cx.weak_entity();
        open_cell_edit_dialog(
            meta.clone(),
            cur,
            is_null,
            Rc::new(move |patch, _w, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.mutations.set_cell(actual_row, col, Some(&meta), patch);
                    cx.notify();
                });
            }),
            Rc::new(move |tsv, _w, cx| {
                let _ = weak_paste.update(cx, |this, cx| {
                    let _ = this
                        .mutations
                        .apply_tsv_paste(&tsv, actual_row, col, &this.store);
                    cx.notify();
                });
            }),
            window,
            cx,
        );
    }

    fn trigger_dml_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let GridSource::Table { ds, spec, .. } = &self.source else {
            return;
        };
        let stmts = self.mutations.preview_dml(
            ds.dialect,
            spec.schema.as_deref(),
            &spec.table,
            &self.store,
        );
        if stmts.is_empty() {
            return;
        }
        let ds_submit = ds.clone();
        let ds_con = ds.clone();
        let submit_cb = self.callbacks.on_submit_dml.clone();
        let con_cb = self.callbacks.on_open_console.clone();
        let stmts_submit = stmts.clone();
        let weak = cx.weak_entity();
        open_dml_preview_dialog(
            stmts,
            Rc::new(move |w, cx| {
                if let Some(cb) = &submit_cb {
                    cb(ds_submit.clone(), stmts_submit.clone(), w, cx);
                }
                let _ = weak.update(cx, |this, cx| {
                    this.mutations.clear_committed();
                    cx.notify();
                });
            }),
            Rc::new(move |script, w, cx| {
                if let Some(cb) = &con_cb {
                    cb(Some(ds_con.clone()), script, w, cx);
                }
            }),
            window,
            cx,
        );
    }

    fn trigger_fk_jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (
            GridSource::Table {
                ds,
                object_id: Some(oid),
                ..
            },
            Some(cat),
        ) = (&self.source, &self.catalog)
        else {
            return;
        };
        let Some((vis_row, vis_col_pos)) = self.selected_anchor else {
            return;
        };
        let Some(&actual_row) = self.projected_rows.get(vis_row) else {
            return;
        };
        let vis_cols = self.layout.visible_columns();
        let Some(&col) = vis_cols.get(vis_col_pos) else {
            return;
        };
        let Some(meta) = self.store.columns().get(col) else {
            return;
        };
        let Ok(Some(detail)) = cat.get_table_detail(*oid) else {
            return;
        };
        let val = self.store.cell_value(actual_row, col);
        let mut targets =
            resolve_referenced_jumps(cat, ds.id, ds.dialect, &detail, &meta.name, &val);
        targets.extend(resolve_referencing_jumps(
            cat, ds.id, ds.dialect, &detail, &meta.name, &val,
        ));
        let ds_c = ds.clone();
        let open_fk = self.callbacks.on_open_fk.clone();
        open_fk_jumps_dialog(
            targets,
            Rc::new(move |t, w, cx| {
                if let Some(cb) = &open_fk {
                    cb(ds_c.clone(), t.target_table, t.sql, w, cx);
                }
            }),
            window,
            cx,
        );
    }

    fn trigger_compare_cells(&self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some((r0, c0)), Some((r1, c1))) = (self.selected_anchor, self.selected_end) else {
            return;
        };
        let vis_cols = self.layout.visible_columns();
        let (Some(&ar0), Some(&ar1), Some(&ac0), Some(&ac1)) = (
            self.projected_rows.get(r0),
            self.projected_rows.get(r1),
            vis_cols.get(c0),
            vis_cols.get(c1),
        ) else {
            return;
        };
        let (lv, _, _) = self.cell_display_effective(ar0, ac0);
        let (rv, _, _) = self.cell_display_effective(ar1, ac1);
        let l_lbl = format!(
            "R{}:{}",
            ar0 + 1,
            self.store.columns().get(ac0).map_or("?", |c| &c.name)
        );
        let r_lbl = format!(
            "R{}:{}",
            ar1 + 1,
            self.store.columns().get(ac1).map_or("?", |c| &c.name)
        );
        open_compare_cells_dialog(l_lbl, lv, r_lbl, rv, window, cx);
    }

    fn trigger_server_reload(
        &mut self,
        count_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (GridSource::Table { ds, spec, .. }, Some(cb)) =
            (&mut self.source, self.callbacks.on_reload.clone())
        else {
            return;
        };
        spec.where_clause = self.where_input.read(cx).value().to_string();
        spec.order_by_clause = self.order_input.read(cx).value().to_string();
        let sql = if count_only {
            spec.build_count_sql()
        } else {
            spec.build_select_sql()
        };
        cb(ds.clone(), sql, count_only, window, cx);
    }

    fn render_table_view(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();
        let vis_cols = self.layout.visible_columns();
        let col_count = vis_cols.len();
        let row_count = self.projected_rows.len();
        let pinned = self.layout.pinned_count();

        let header = h_flex()
            .w_full()
            .h(px(26.0))
            .bg(theme.tab_bar)
            .border_b_1()
            .border_color(theme.border)
            .font_family(mono.clone())
            .text_xs()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .overflow_hidden()
            .child(
                div()
                    .w(px(50.0))
                    .flex_shrink_0()
                    .px_1p5()
                    .border_r_1()
                    .border_color(theme.border)
                    .text_color(theme.muted_foreground)
                    .child("#"),
            )
            .children(vis_cols.iter().enumerate().map(|(pos, &col)| {
                let meta = self.store.columns().get(col);
                let name = meta.map_or("?", |m| m.name.as_str());
                let pk = meta.is_some_and(|m| m.primary_key);
                let sort_badge = self
                    .sorts
                    .iter()
                    .find(|s| s.col == col)
                    .map(|s| match s.dir {
                        SortDir::Asc => " ▲",
                        SortDir::Desc => " ▼",
                    });
                let w = self.layout.width_of(col);
                let is_pinned = pos < pinned;
                div()
                    .id(SharedString::from(format!("gh-{pos}")))
                    .min_w(px(w))
                    .flex_basis(px(w))
                    .flex_grow(w)
                    .flex_shrink_0()
                    .overflow_hidden()
                    .px_2()
                    .when(pos + 1 < col_count || pos + 1 == pinned, |d| {
                        d.border_r_1().border_color(if pos + 1 == pinned {
                            theme.accent
                        } else {
                            theme.border
                        })
                    })
                    .cursor_pointer()
                    .truncate()
                    .text_color(if is_pinned {
                        theme.primary
                    } else {
                        theme.foreground
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_sort(col, cx);
                    }))
                    .child(format!(
                        "{}{name}{}",
                        if pk { "🔑 " } else { "" },
                        sort_badge.unwrap_or("")
                    ))
            }));

        let store = self.store.clone();
        let vis_cols_row = vis_cols.clone();
        let border = theme.border;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let alt_bg = theme.muted;
        let accent = theme.accent;
        let success = theme.success;
        let danger = theme.danger;
        let heatmap_mode = self.heatmap;

        let list = uniform_list(
            "rudmes-grid-rows",
            row_count,
            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                range
                    .map(|vis_r| {
                        let Some(&actual_r) = this.projected_rows.get(vis_r) else {
                            return div().h(px(22.0)).into_any_element();
                        };
                        let status = this.mutations.row_status(actual_r);
                        let row_tint = match status {
                            RowStatus::Inserted => Some(hsla(0.38, 0.55, 0.45, 0.14)),
                            RowStatus::Updated => Some(hsla(0.58, 0.65, 0.50, 0.14)),
                            RowStatus::Deleted => Some(hsla(0.0, 0.70, 0.50, 0.16)),
                            RowStatus::Clean if vis_r % 2 == 1 => Some(alt_bg),
                            RowStatus::Clean => None,
                        };
                        let mut row_el = h_flex()
                            .id(SharedString::from(format!("gr-{vis_r}")))
                            .h(px(22.0))
                            .w_full()
                            .border_b_1()
                            .border_color(border)
                            .font_family(mono.clone())
                            .font_features(tabular_nums())
                            .text_xs()
                            .overflow_hidden()
                            .child(
                                div()
                                    .w(px(50.0))
                                    .flex_shrink_0()
                                    .px_1p5()
                                    .border_r_1()
                                    .border_color(border)
                                    .text_color(match status {
                                        RowStatus::Inserted => success,
                                        RowStatus::Deleted => danger,
                                        RowStatus::Updated => accent,
                                        RowStatus::Clean => muted,
                                    })
                                    .child((actual_r + 1).to_string()),
                            );
                        if let Some(bg) = row_tint {
                            row_el = row_el.bg(bg);
                        }

                        row_el
                            .children(vis_cols_row.iter().enumerate().map(|(pos, &col)| {
                                let (txt, is_null, is_trunc) =
                                    this.cell_display_effective(actual_r, col);
                                let w = this.layout.width_of(col);
                                let selected = this.selected_anchor == Some((vis_r, pos))
                                    || this.selected_end == Some((vis_r, pos));
                                let heat_bg = if heatmap_mode != HeatmapMode::Off {
                                    this.col_bounds.get(col).copied().flatten().and_then(
                                        |(lo, hi)| {
                                            store.cell_as_f64(actual_r, col).map(|v| {
                                                let t = heatmap_intensity(v, lo, hi, heatmap_mode);
                                                if t >= 0.0 {
                                                    hsla(0.56, 0.72, 0.48, t * 0.28)
                                                } else {
                                                    hsla(0.02, 0.72, 0.48, (-t) * 0.28)
                                                }
                                            })
                                        },
                                    )
                                } else {
                                    None
                                };

                                div()
                                    .id(SharedString::from(format!("gc-{vis_r}-{pos}")))
                                    .min_w(px(w))
                                    .flex_basis(px(w))
                                    .flex_grow(w)
                                    .flex_shrink_0()
                                    .overflow_hidden()
                                    .h_full()
                                    .px_2()
                                    .when(pos + 1 < col_count, |d| {
                                        d.border_r_1().border_color(border)
                                    })
                                    .truncate()
                                    .cursor_pointer()
                                    .when_some(heat_bg, |d, hb| d.bg(hb))
                                    .when(selected, |d| d.border_1().border_color(accent))
                                    .text_color(if is_null {
                                        muted
                                    } else if is_trunc {
                                        accent
                                    } else {
                                        fg
                                    })
                                    .on_click(cx.listener(
                                        move |this, ev: &gpui::ClickEvent, w, cx| {
                                            if ev.modifiers().shift
                                                && this.selected_anchor.is_some()
                                            {
                                                this.selected_end = Some((vis_r, pos));
                                            } else {
                                                this.selected_anchor = Some((vis_r, pos));
                                                this.selected_end = None;
                                            }
                                            this.notify_inspector(vis_r, col, w, cx);
                                            if ev.click_count() >= 2 {
                                                this.open_edit_selected(w, cx);
                                            }
                                            cx.notify();
                                        },
                                    ))
                                    .child(txt)
                            }))
                            .into_any_element()
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll_handle)
        .size_full();

        let total_w: f32 = 50.0
            + vis_cols
                .iter()
                .map(|&c| self.layout.width_of(c))
                .sum::<f32>();

        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                div()
                    .id(SharedString::from(format!(
                        "rudmes-grid-hscroll-{}",
                        self.tab_id
                    )))
                    .size_full()
                    .overflow_x_scroll()
                    .track_scroll(&self.h_scroll_handle)
                    .child(
                        v_flex()
                            .h_full()
                            .w_full()
                            .min_w(px(total_w.max(200.0)))
                            .child(header)
                            .child(div().flex_1().min_h_0().w_full().child(list)),
                    ),
            )
            .child(ScrollableMask::new(Axis::Horizontal, &self.h_scroll_handle))
            .child(Scrollbar::horizontal(&self.h_scroll_handle))
            .child(Scrollbar::vertical(&self.scroll_handle))
            .into_any_element()
    }

    fn render_transpose_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();
        let vis_cols = self.layout.visible_columns();
        let sample_rows: Vec<usize> = self.projected_rows.iter().copied().take(8).collect();
        v_flex()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .font_family(mono)
            .font_features(tabular_nums())
            .text_xs()
            .child(
                h_flex()
                    .h(px(26.0))
                    .bg(theme.tab_bar)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .w(px(160.0))
                            .flex_shrink_0()
                            .px_2()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Column"),
                    )
                    .children(sample_rows.iter().map(|&r| {
                        div()
                            .w(px(150.0))
                            .flex_shrink_0()
                            .px_2()
                            .border_l_1()
                            .border_color(theme.border)
                            .text_color(theme.muted_foreground)
                            .child(format!("Row {}", r + 1))
                    })),
            )
            .children(vis_cols.into_iter().take(40).map(|col| {
                let name = self
                    .store
                    .columns()
                    .get(col)
                    .map_or("?", |m| m.name.as_str());
                h_flex()
                    .h(px(24.0))
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .w(px(160.0))
                            .flex_shrink_0()
                            .px_2()
                            .bg(theme.tab_bar)
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .truncate()
                            .child(name.to_string()),
                    )
                    .children(sample_rows.iter().map(|&r| {
                        let (txt, is_null, _) = self.cell_display_effective(r, col);
                        div()
                            .w(px(150.0))
                            .flex_shrink_0()
                            .px_2()
                            .border_l_1()
                            .border_color(theme.border)
                            .truncate()
                            .text_color(if is_null {
                                theme.muted_foreground
                            } else {
                                theme.foreground
                            })
                            .child(txt)
                    }))
            }))
            .into_any_element()
    }

    fn render_single_record_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();
        let vis_row = self.selected_anchor.map_or(0, |(r, _)| r);
        let Some(&actual_r) = self.projected_rows.get(vis_row) else {
            return div()
                .p_4()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("No row to display.")
                .into_any_element();
        };
        v_flex()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .p_3()
            .gap_1p5()
            .font_family(mono)
            .text_xs()
            .child(div().text_color(theme.muted_foreground).child(format!(
                "Record #{} of {}",
                actual_r + 1,
                self.projected_rows.len()
            )))
            .children(
                self.layout
                    .visible_columns()
                    .into_iter()
                    .take(40)
                    .map(|col| {
                        let meta = self.store.columns().get(col);
                        let (txt, is_null, _) = self.cell_display_effective(actual_r, col);
                        h_flex()
                            .px_2p5()
                            .py_1()
                            .rounded_sm()
                            .border_1()
                            .border_color(theme.border)
                            .gap_3()
                            .child(
                                div()
                                    .w(px(180.0))
                                    .flex_shrink_0()
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(theme.muted_foreground)
                                    .child(format!(
                                        "{} ({})",
                                        meta.map_or("?", |m| &m.name),
                                        meta.map_or("?", |m| &m.data_type)
                                    )),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_color(if is_null {
                                        theme.muted_foreground
                                    } else {
                                        theme.foreground
                                    })
                                    .child(txt),
                            )
                    }),
            )
            .into_any_element()
    }
}

impl EventEmitter<PanelEvent> for DataGridPanel {}
impl Focusable for DataGridPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl BasePanel for DataGridPanel {
    fn panel_name(&self) -> &'static str {
        "data_grid"
    }
    fn closable(&self, _cx: &App) -> bool {
        true
    }
    fn on_removed(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        let bytes = self.store.approx_heap_bytes();
        // Replace store with tiny empty allocation & ask macOS malloc to reclaim RAM (P3-20).
        self.store = Arc::new(ChunkedColumnStore::new(Vec::new()));
        self.projected_rows.clear();
        if bytes >= 4 * 1024 * 1024
            && let Some(reclaim) = &self.callbacks.on_reclaim_memory
        {
            reclaim();
        }
    }
}
impl Panel for DataGridPanel {
    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        if self.mutations.is_dirty() {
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

impl Render for DataGridPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();
        let (sel_rows, sel_cols) = self.selection_rect();
        let agg: Option<SelectionAggregates> = if !sel_rows.is_empty() && !sel_cols.is_empty() {
            Some(aggregate_selection(&self.store, &sel_rows, &sel_cols))
        } else {
            None
        };
        let is_table = matches!(self.source, GridSource::Table { .. });
        let dirty = self.mutations.is_dirty();
        let dirty_count = self.mutations.dirty_count();
        let mem_mb = self.store.approx_heap_bytes() as f64 / (1024.0 * 1024.0);
        let page_summary = match &self.source {
            GridSource::Table { spec, .. } => Some(spec.page.clone()),
            _ => None,
        };
        let truncated_cap = self.store.was_truncated_by_cap();
        let max_cap = self.store.max_row_cap();

        let body = match self.view_mode {
            GridViewMode::Table => self.render_table_view(cx),
            GridViewMode::Transpose => self.render_transpose_view(cx),
            GridViewMode::SingleRecord => self.render_single_record_view(cx),
        };

        v_flex()
            .id(SharedString::from(format!("dg-{}", self.tab_id)))
            .key_context("DataGrid")
            .size_full()
            .bg(theme.background)
            .on_action(cx.listener(|this, _: &ColumnsList, window, cx| {
                this.open_columns_popup(window, cx);
            }))
            .when(truncated_cap, |this| {
                this.child(
                    div()
                        .px_2p5()
                        .py_1()
                        .bg(hsla(0.11, 0.85, 0.50, 0.16))
                        .text_xs()
                        .text_color(theme.warning)
                        .child(format!(
                            "Row safety cap reached ({max_cap} rows loaded). Add a WHERE filter or paginate to inspect more rows."
                        )),
                )
            })
            .child(
                h_flex()
                    .px_2p5()
                    .py_1p5()
                    .gap_1p5()
                    .border_b_2()
                    .border_color(brutal_ink(theme.mode.is_dark()))
                    .bg(theme.tab_bar)
                    .flex_wrap()
                    .items_center()
                    .child(
                        Button::new(SharedString::from(format!("dg-mt-{}", self.tab_id)))
                            .xsmall()
                            .ghost()
                            .selected(self.view_mode == GridViewMode::Table)
                            .label("Table")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.view_mode = GridViewMode::Table;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("dg-mtr-{}", self.tab_id)))
                            .xsmall()
                            .ghost()
                            .selected(self.view_mode == GridViewMode::Transpose)
                            .label("Transpose")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.view_mode = GridViewMode::Transpose;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("dg-msr-{}", self.tab_id)))
                            .xsmall()
                            .ghost()
                            .selected(self.view_mode == GridViewMode::SingleRecord)
                            .label("Record")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.view_mode = GridViewMode::SingleRecord;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("dg-cols-{}", self.tab_id)))
                            .xsmall()
                            .ghost()
                            .label("Columns")
                            .tooltip("Columns list, pin, hide & auto-fit (⌘F12)")
                            .on_click(cx.listener(|this, _, w, cx| {
                                this.open_columns_popup(w, cx);
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("dg-flt-{}", self.tab_id)))
                            .xsmall()
                            .ghost()
                            .selected(self.filter_bar_open)
                            .label("Filters")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.filter_bar_open = !this.filter_bar_open;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("dg-hm-{}", self.tab_id)))
                            .xsmall()
                            .ghost()
                            .label(match self.heatmap {
                                HeatmapMode::Off => "Heatmap: Off",
                                HeatmapMode::Sequential => "Heatmap: Seq",
                                HeatmapMode::Diverging => "Heatmap: Div",
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.heatmap = match this.heatmap {
                                    HeatmapMode::Off => HeatmapMode::Sequential,
                                    HeatmapMode::Sequential => HeatmapMode::Diverging,
                                    HeatmapMode::Diverging => HeatmapMode::Off,
                                };
                                cx.notify();
                            })),
                    )
                    .when(is_table, |this| {
                        this.child(
                            Button::new(SharedString::from(format!("dg-add-{}", self.tab_id)))
                                .xsmall()
                                .ghost()
                                .label("+ Row")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let _ = this.mutations.add_row(this.store.col_count());
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new(SharedString::from(format!("dg-cln-{}", self.tab_id)))
                                .xsmall()
                                .ghost()
                                .label("Clone")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some((vr, _)) = this.selected_anchor
                                        && let Some(&ar) = this.projected_rows.get(vr)
                                    {
                                        let _ = this.mutations.clone_row(&this.store, ar);
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(
                            Button::new(SharedString::from(format!("dg-del-{}", self.tab_id)))
                                .xsmall()
                                .ghost()
                                .label("Del")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let (rows, _) = this.selection_rect();
                                    this.mutations.delete_rows(&rows);
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new(SharedString::from(format!("dg-undo-{}", self.tab_id)))
                                .xsmall()
                                .ghost()
                                .label("Undo")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if this.mutations.undo() {
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(
                            Button::new(SharedString::from(format!("dg-redo-{}", self.tab_id)))
                                .xsmall()
                                .ghost()
                                .label("Redo")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if this.mutations.redo() {
                                        cx.notify();
                                    }
                                })),
                        )
                        .child(
                            Button::new(SharedString::from(format!("dg-fk-{}", self.tab_id)))
                                .xsmall()
                                .ghost()
                                .label("FK Jump")
                                .tooltip("Navigate referenced/referencing rows (⌘B)")
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.trigger_fk_jump(w, cx);
                                })),
                        )
                    })
                    .when(self.selected_end.is_some(), |this| {
                        this.child(
                            Button::new(SharedString::from(format!("dg-cmp-{}", self.tab_id)))
                                .xsmall()
                                .outline()
                                .label("Compare")
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.trigger_compare_cells(w, cx);
                                })),
                        )
                    })
                    .when(dirty, |this| {
                        this.child(
                            Button::new(SharedString::from(format!("dg-rev-{}", self.tab_id)))
                                .xsmall()
                                .ghost()
                                .label("Revert")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.mutations.revert_all();
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new(SharedString::from(format!("dg-dml-{}", self.tab_id)))
                                .xsmall()
                                .primary()
                                .label(format!("Preview DML ({dirty_count})"))
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.trigger_dml_preview(w, cx);
                                })),
                        )
                    })
                    .child(
                        h_flex()
                            .ml_auto()
                            .gap_1()
                            .child(
                                Button::new(SharedString::from(format!("dg-chart-{}", self.tab_id)))
                                    .xsmall()
                                    .ghost()
                                    .label("Chart")
                                    .tooltip("Native Chart View (Bar/Line/Area/Scatter/Pie/Histogram)")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        open_chart_dialog(this.store.clone(), w, cx);
                                    })),
                            )
                            .when_some(self.catalog.clone(), |this, cat| {
                                this.child(
                                    Button::new(SharedString::from(format!(
                                        "dg-erd-{}",
                                        self.tab_id
                                    )))
                                    .xsmall()
                                    .ghost()
                                    .label("ERD")
                                    .tooltip("Generate ERD Diagram & export Mermaid/DOT/PlantUML/GraphML/SVG")
                                    .on_click(cx.listener(move |this, _, w, cx| {
                                        if let Some(ds) = this.active_ds()
                                            && let Ok(graph) =
                                                rudmes_diagram::ErdGraph::from_catalog(&cat, ds.id, None)
                                        {
                                            open_erd_dialog(graph, w, cx);
                                        }
                                    })),
                                )
                            })
                            .child(
                                Button::new(SharedString::from(format!("dg-exp-{}", self.tab_id)))
                                    .xsmall()
                                    .ghost()
                                    .label("Export")
                                    .tooltip("Export Data (15 formats incl. CSV, JSON, SQL, Markdown, XLSX)")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        let tbl = match &this.source {
                                            GridSource::Table { spec, .. } => spec.table.clone(),
                                            _ => this.title.to_string(),
                                        };
                                        open_export_dialog(
                                            this.store.clone(),
                                            tbl,
                                            this.dialect(),
                                            w,
                                            cx,
                                        );
                                    })),
                            )
                            .when(is_table, |this| {
                                this.child(
                                    Button::new(SharedString::from(format!(
                                        "dg-mod-{}",
                                        self.tab_id
                                    )))
                                    .xsmall()
                                    .ghost()
                                    .label("Modify")
                                    .tooltip("Visual Modify Table DDL (⌘F6)")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        if let GridSource::Table { ds, spec, .. } = &this.source {
                                            let ds_c = ds.clone();
                                            let ds_con = ds.clone();
                                            let submit_cb = this.callbacks.on_submit_dml.clone();
                                            let con_cb = this.callbacks.on_open_console.clone();
                                            let cached_cols: Vec<rudmes_storage::CachedColumn> = this
                                                .store
                                                .columns()
                                                .iter()
                                                .map(|c| rudmes_storage::CachedColumn {
                                                    ordinal: c.ordinal,
                                                    name: c.name.clone(),
                                                    data_type: c.data_type.clone(),
                                                    nullable: c.nullable,
                                                    primary_key: c.primary_key,
                                                    default_expr: None,
                                                    is_generated: c.is_generated,
                                                    comment: c.comment.clone(),
                                                })
                                                .collect();
                                            open_modify_table_dialog(
                                                ds.dialect,
                                                spec.schema.clone(),
                                                spec.table.clone(),
                                                cached_cols,
                                                Rc::new(move |sql, w, cx| {
                                                    if let Some(cb) = &submit_cb {
                                                        cb(ds_c.clone(), vec![sql], w, cx);
                                                    }
                                                }),
                                                Rc::new(move |sql, w, cx| {
                                                    if let Some(cb) = &con_cb {
                                                        cb(Some(ds_con.clone()), sql, w, cx);
                                                    }
                                                }),
                                                w,
                                                cx,
                                            );
                                        }
                                    })),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "dg-grn-{}",
                                        self.tab_id
                                    )))
                                    .xsmall()
                                    .ghost()
                                    .label("Grants")
                                    .tooltip("Visual Modify Grants / Privileges")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        if let GridSource::Table { ds, spec, .. } = &this.source {
                                            let ds_con = ds.clone();
                                            let con_cb = this.callbacks.on_open_console.clone();
                                            open_grants_dialog(
                                                ds.dialect,
                                                spec.schema.clone(),
                                                spec.table.clone(),
                                                Rc::new(move |sql, w, cx| {
                                                    if let Some(cb) = &con_cb {
                                                        cb(Some(ds_con.clone()), sql, w, cx);
                                                    }
                                                }),
                                                w,
                                                cx,
                                            );
                                        }
                                    })),
                                )
                            })
                            .child(
                                Button::new(SharedString::from(format!("dg-sq-{}", self.tab_id)))
                                    .xsmall()
                                    .ghost()
                                    .label("Query")
                                    .tooltip("Show / Copy backing SQL")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        let sql = this.current_sql();
                                        let ds = this.active_ds();
                                        let con = this.callbacks.on_open_console.clone();
                                        open_query_preview_dialog(
                                            sql,
                                            Rc::new(move |s, w, cx| {
                                                if let Some(cb) = &con {
                                                    cb(ds.clone(), s, w, cx);
                                                }
                                            }),
                                            w,
                                            cx,
                                        );
                                    })),
                            )
                            .when(is_table, |this| {
                                this.child(
                                    Button::new(SharedString::from(format!(
                                        "dg-rel-{}",
                                        self.tab_id
                                    )))
                                    .xsmall()
                                    .ghost()
                                    .icon(Icon::empty().path("icons/refresh-cw.svg"))
                                    .tooltip("Reload page")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.trigger_server_reload(false, w, cx);
                                    })),
                                )
                            }),
                    ),
            )
            .when(self.filter_bar_open, |this| {
                this.child(
                    h_flex()
                        .px_2()
                        .py_1()
                        .gap_1p5()
                        .border_b_1()
                        .border_color(theme.border)
                        .bg(theme.sidebar)
                        .items_center()
                        .when(is_table, |f| {
                            f.child(div().flex_1().child(Input::new(&self.where_input).xsmall()))
                                .child(div().w(px(180.0)).child(Input::new(&self.order_input).xsmall()))
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "dg-apply-{}",
                                        self.tab_id
                                    )))
                                    .xsmall()
                                    .primary()
                                    .label("Apply")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.trigger_server_reload(false, w, cx);
                                    })),
                                )
                        })
                        .child(div().w(px(180.0)).child(Input::new(&self.find_input).xsmall())),
                )
            })
            .child(body)
            .child(
                h_flex()
                    .px_2p5()
                    .py_1()
                    .gap_2()
                    .border_t_1()
                    .border_color(theme.border)
                    .bg(theme.tab_bar)
                    .font_family(mono)
                    .font_features(tabular_nums())
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .items_center()
                    .child(format!(
                        "{}/{} rows • {} cols • {:.2} MB • {}",
                        self.projected_rows.len(),
                        self.store.row_count(),
                        self.store.col_count(),
                        mem_mb,
                        self.dialect().display_name()
                    ))
                    .when_some(agg, |this, a| {
                        let sum_txt = a.sum.map(|v| format!(" SUM={v:.2}")).unwrap_or_default();
                        let avg_txt = a.avg.map(|v| format!(" AVG={v:.2}")).unwrap_or_default();
                        let med_txt = a.median.map(|v| format!(" MED={v:.2}")).unwrap_or_default();
                        let cv_txt = a.cv.map(|v| format!(" CV={v:.2}")).unwrap_or_default();
                        this.child(
                            div()
                                .text_color(theme.foreground)
                                .child(format!(
                                    "Sel {}r×{}c CNT={} NUM={}{sum_txt}{avg_txt}{med_txt}{cv_txt}",
                                    a.rows, a.cols, a.count, a.count_nums
                                )),
                        )
                    })
                    .when_some(page_summary, |this, pg| {
                        this.child(
                            h_flex()
                                .ml_auto()
                                .gap_1()
                                .items_center()
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "dg-pf-{}",
                                        self.tab_id
                                    )))
                                    .xsmall()
                                    .ghost()
                                    .label("«")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        if let GridSource::Table { spec, .. } = &mut this.source {
                                            spec.page.first_page();
                                        }
                                        this.trigger_server_reload(false, w, cx);
                                    })),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "dg-pp-{}",
                                        self.tab_id
                                    )))
                                    .xsmall()
                                    .ghost()
                                    .label("‹")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        if let GridSource::Table { spec, .. } = &mut this.source {
                                            spec.page.prev_page();
                                        }
                                        this.trigger_server_reload(false, w, cx);
                                    })),
                                )
                                .child(format!(
                                    "P{}{}",
                                    pg.page_index + 1,
                                    pg.total_rows
                                        .map(|t| format!(" ({t} total)"))
                                        .unwrap_or_default()
                                ))
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "dg-pn-{}",
                                        self.tab_id
                                    )))
                                    .xsmall()
                                    .ghost()
                                    .label("›")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        if let GridSource::Table { spec, .. } = &mut this.source {
                                            spec.page.next_page();
                                        }
                                        this.trigger_server_reload(false, w, cx);
                                    })),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "dg-ps-{}",
                                        self.tab_id
                                    )))
                                    .xsmall()
                                    .ghost()
                                    .label(format!("{}/p", pg.page_size))
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        if let GridSource::Table { spec, .. } = &mut this.source {
                                            let ix = PAGE_SIZE_PRESETS
                                                .iter()
                                                .position(|&s| s == spec.page.page_size)
                                                .unwrap_or(0);
                                            let next = PAGE_SIZE_PRESETS[(ix + 1) % PAGE_SIZE_PRESETS.len()];
                                            spec.page.set_page_size(next);
                                        }
                                        this.trigger_server_reload(false, w, cx);
                                    })),
                                )
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "dg-cnt-{}",
                                        self.tab_id
                                    )))
                                    .xsmall()
                                    .ghost()
                                    .label("Count")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.trigger_server_reload(true, w, cx);
                                    })),
                                )
                                .child(div().w(px(58.0)).child(Input::new(&self.goto_input).xsmall()))
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "dg-go-{}",
                                        self.tab_id
                                    )))
                                    .xsmall()
                                    .ghost()
                                    .label("Go")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        if let Ok(row_num) =
                                            this.goto_input.read(cx).value().trim().parse::<u64>()
                                            && let GridSource::Table { spec, .. } = &mut this.source
                                        {
                                            spec.page.goto_row(row_num);
                                            this.trigger_server_reload(false, w, cx);
                                        }
                                    })),
                                ),
                        )
                    }),
            )
    }
}
