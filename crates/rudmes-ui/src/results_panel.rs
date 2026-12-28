//! Bottom-drawer Query Results panel (`P2-09`) supporting multiple result tabs,
//! Pin/Rename tab, separate exec/fetch timings, affected rows, and error-to-line jump.

use crate::phase5_dialogs::open_export_dialog;
use crate::theme::{brutal_ink, brutal_shadow, brutal_tint, tabular_nums};
use gpui::{
    App, AppContext as _, Axis, Context, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled, UniformListScrollHandle, Window, div, point,
    prelude::FluentBuilder as _, px, uniform_list,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::dock::{BasePanel, Panel, PanelEvent};
use gpui_component::input::{Input, InputState};
use gpui_component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_component::scroll::{ScrollableMask, Scrollbar};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use rudmes_core::{ColumnMeta, DataSourceConfig, DialectId, ErrorLocation, SqlValue};
use rudmes_grid::ChunkedColumnStore;
use std::rc::Rc;
use std::sync::Arc;

/// One executed result set tab shown inside [`ResultsPanel`].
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
    pub source_tab_id: Option<String>,
}

pub type JumpToErrorCb = Rc<dyn Fn(Option<String>, u32, u32, String, &mut Window, &mut App)>;
pub type RefreshResultTabCb =
    Rc<dyn Fn(u64, String, Option<DataSourceConfig>, Vec<SqlValue>, &mut Window, &mut App)>;

/// Dockable bottom drawer panel displaying streaming result sets cleanly.
pub struct ResultsPanel {
    focus_handle: FocusHandle,
    tabs: Vec<ResultTab>,
    active_ix: usize,
    next_id: u64,
    scroll_handle: UniformListScrollHandle,
    h_scroll_handle: ScrollHandle,
    tabs_scroll_handle: ScrollHandle,
    on_jump_error: Option<JumpToErrorCb>,
    on_refresh_tab: Option<RefreshResultTabCb>,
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
            scroll_handle: UniformListScrollHandle::new(),
            h_scroll_handle: ScrollHandle::new(),
            tabs_scroll_handle: ScrollHandle::new(),
            on_jump_error,
            on_refresh_tab,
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
        done: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
            tab.columns = columns;
            tab.rows = rows;
            tab.affected_rows = affected_rows;
            tab.exec_ms = exec_ms;
            tab.fetch_ms = fetch_ms;
            tab.error = error;
            tab.error_location = error_location;
            tab.refreshing = !done;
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

        if reuse_unpinned && let Some(pos) = self.tabs.iter().position(|t| !t.pinned) {
            self.tabs[pos] = tab;
            self.active_ix = pos;
        } else {
            self.tabs.push(tab);
            self.active_ix = self.tabs.len().saturating_sub(1);
        }
        cx.notify();
        assigned_id
    }

    /// Appends rows streamed from a bounded driver channel into the active tab.
    pub fn append_batch(&mut self, rows: Vec<Vec<String>>, fetch_ms: f64, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get_mut(self.active_ix) {
            tab.rows.extend(rows);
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
            tab.rows.extend(rows);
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
        cx.notify();
    }

    fn close_tabs_to_right(&mut self, anchor_tab_id: u64, cx: &mut Context<Self>) {
        apply_close_tabs_to_right(&mut self.tabs, &mut self.active_ix, anchor_tab_id);
        cx.notify();
    }

    fn close_unpinned_tabs(&mut self, cx: &mut Context<Self>) {
        apply_close_unpinned_tabs(&mut self.tabs, &mut self.active_ix);
        cx.notify();
    }

    fn close_all_tabs(&mut self, cx: &mut Context<Self>) {
        self.tabs.clear();
        self.active_ix = 0;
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

        let Some(active) = self.tabs.get(self.active_ix).cloned() else {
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

        let active_id_for_refresh = active.id;
        let active_sql_for_refresh = active.sql_preview.clone();
        let active_ds_for_refresh = active.data_source.clone();
        let active_params_for_refresh = active.bound_params.clone();
        let active_refreshing = active.refreshing;
        let can_refresh =
            active_ds_for_refresh.is_some() && !active_sql_for_refresh.trim().is_empty();
        let can_export = active.error.is_none() && !active.columns.is_empty();
        let tab_for_export = active.clone();
        let refresh_cb = self.on_refresh_tab.clone();
        let refresh_cb_menu = self.on_refresh_tab.clone();
        let weak_self = cx.weak_entity();
        let tab_count = self.tabs.len();
        let show_scroll_arrows = tab_count > 3;

        let tab_items = self.tabs.iter().enumerate().map(|(ix, t)| {
            let is_active = ix == self.active_ix;
            let tab_id = t.id;
            let tab_title = t.title.clone();
            let is_pinned = t.pinned;
            let tab_snapshot = t.clone();
            let can_tab_refresh =
                t.data_source.is_some() && !t.sql_preview.trim().is_empty() && !t.refreshing;
            let can_tab_export = t.error.is_none() && !t.columns.is_empty();
            let has_others = tab_count > 1;
            let has_right = ix + 1 < tab_count;
            let weak_menu = weak_self.clone();
            let refresh_for_tab = refresh_cb_menu.clone();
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
                    let w_pin = weak_menu.clone();
                    let w_rename = weak_menu.clone();
                    let w_close = weak_menu.clone();
                    let w_others = weak_menu.clone();
                    let w_right = weak_menu.clone();
                    let w_unpinned = weak_menu.clone();
                    let w_all = weak_menu.clone();
                    let title_for_rename = tab_title.clone();
                    let snap_refresh = tab_snapshot.clone();
                    let snap_export = tab_snapshot.clone();
                    let ref_cb = refresh_for_tab.clone();

                    menu.label(tab_title.clone())
                        .item(
                            PopupMenuItem::new("Refresh Tab")
                                .icon(Icon::empty().path("icons/refresh-cw.svg"))
                                .disabled(!can_tab_refresh || ref_cb.is_none())
                                .on_click(move |_, window, cx| {
                                    if let Some(cb) = &ref_cb {
                                        let cb = cb.clone();
                                        let snap = snap_refresh.clone();
                                        window.defer(cx, move |window, cx| {
                                            cb(
                                                snap.id,
                                                snap.sql_preview,
                                                snap.data_source,
                                                snap.bound_params,
                                                window,
                                                cx,
                                            );
                                        });
                                    }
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
                        .item(
                            PopupMenuItem::new("Rename Tab…").on_click(move |_, window, cx| {
                                let w = w_rename.clone();
                                let cur = title_for_rename.clone();
                                window.defer(cx, move |window, cx| {
                                    let _ = w.update(cx, |this, cx| {
                                        this.open_rename_dialog(tab_id, cur, window, cx);
                                    });
                                });
                            }),
                        )
                        .item(
                            PopupMenuItem::new("Export Data (CSV / SQL INSERT / JSON)…")
                                .icon(Icon::empty().path("icons/file-text.svg"))
                                .disabled(!can_tab_export)
                                .on_click(move |_, window, cx| {
                                    let snap = snap_export.clone();
                                    window.defer(cx, move |window, cx| {
                                        let store = Arc::new(result_tab_to_store(&snap));
                                        let table = infer_table_name_from_sql(
                                            &snap.sql_preview,
                                            &snap.title,
                                        );
                                        let dialect = snap
                                            .data_source
                                            .as_ref()
                                            .map_or(DialectId::PostgreSql, |ds| ds.dialect);
                                        open_export_dialog(store, table, dialect, window, cx);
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
        });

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
                            .on_click(move |_, window, cx| {
                                if let Some(cb) = &refresh_cb {
                                    cb(
                                        active_id_for_refresh,
                                        active_sql_for_refresh.clone(),
                                        active_ds_for_refresh.clone(),
                                        active_params_for_refresh.clone(),
                                        window,
                                        cx,
                                    );
                                }
                            }),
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
                            .on_click(move |_, window, cx| {
                                let store = Arc::new(result_tab_to_store(&tab_for_export));
                                let table = infer_table_name_from_sql(
                                    &tab_for_export.sql_preview,
                                    &tab_for_export.title,
                                );
                                let dialect = tab_for_export
                                    .data_source
                                    .as_ref()
                                    .map_or(DialectId::PostgreSql, |ds| ds.dialect);
                                open_export_dialog(store, table, dialect, window, cx);
                            }),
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
                                let active_id = active.id;
                                let active_title = active.title.clone();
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
                            .child(match active.affected_rows {
                                Some(n) => format!("{n} affected • exec {:.1} ms", active.exec_ms),
                                None => format!(
                                    "{} rows • exec {:.1} ms • fetch {:.1} ms",
                                    active.rows.len(),
                                    active.exec_ms,
                                    active.fetch_ms
                                ),
                            }),
                    ),
            );

        if let Some(err_msg) = active.error {
            let loc = active.error_location;
            let src_tab = active.source_tab_id.clone();
            let jump_cb = self.on_jump_error.clone();
            let msg_copy = err_msg.clone();

            return v_flex()
                .size_full()
                .bg(theme.sidebar)
                .child(tab_strip)
                .child(
                    h_flex()
                        .m_3()
                        .p_3()
                        .rounded(px(4.0))
                        .border_2()
                        .border_color(theme.danger)
                        .bg(theme.background)
                        .shadow(brutal_shadow(is_dark, 3.0))
                        .gap_2p5()
                        .items_center()
                        .child(
                            Icon::empty()
                                .path("icons/circle-x.svg")
                                .small()
                                .text_color(theme.danger),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .font_family(mono)
                                .text_color(theme.danger)
                                .child(err_msg),
                        )
                        .when_some(loc, |this, l| {
                            this.child(
                                Button::new("res-jump-err")
                                    .outline()
                                    .xsmall()
                                    .label(format!("Jump to {}:{}", l.line, l.column))
                                    .on_click(move |_, window, cx| {
                                        if let Some(cb) = &jump_cb {
                                            cb(
                                                src_tab.clone(),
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

        if active.columns.is_empty() {
            return v_flex()
                .size_full()
                .bg(theme.sidebar)
                .child(tab_strip)
                .child(
                    div()
                        .p_4()
                        .text_xs()
                        .text_color(theme.success)
                        .child(format!(
                            "Statement executed successfully ({} rows affected).",
                            active.affected_rows.unwrap_or(0)
                        )),
                )
                .into_any_element();
        }

        let cols = active.columns;
        let rows = active.rows;
        let col_count = cols.len();
        let row_count = rows.len();
        let col_widths = compute_result_col_widths(&cols, &rows);
        let total_w: f32 = col_widths.iter().sum::<f32>().max(120.0);
        let col_widths_rows = col_widths.clone();
        let border = theme.border;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let surface_alt = theme.muted;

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
            .children(cols.iter().enumerate().map(|(c_ix, c)| {
                let cw = col_widths.get(c_ix).copied().unwrap_or(140.0);
                div()
                    .min_w(px(cw))
                    .flex_basis(px(cw))
                    .flex_grow(cw)
                    .flex_shrink_0()
                    .overflow_hidden()
                    .px_2()
                    .when(c_ix + 1 < col_count, |d| {
                        d.border_r_1().border_color(border)
                    })
                    .truncate()
                    .child(c.clone())
            }));

        let list = uniform_list("rudmes-results-rows", row_count, move |range, _, _| {
            range
                .map(|r_ix| {
                    let Some(row) = rows.get(r_ix) else {
                        return div().h(px(22.0)).into_any_element();
                    };
                    render_result_row(
                        r_ix,
                        row,
                        col_count,
                        &col_widths_rows,
                        &mono,
                        border,
                        fg,
                        muted,
                        surface_alt,
                    )
                })
                .collect::<Vec<_>>()
        })
        .track_scroll(&self.scroll_handle)
        .size_full();

        v_flex()
            .size_full()
            .bg(theme.sidebar)
            .child(tab_strip)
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
    col_count: usize,
    col_widths: &[f32],
    mono: &SharedString,
    border: gpui::Hsla,
    fg: gpui::Hsla,
    muted: gpui::Hsla,
    surface_alt: gpui::Hsla,
) -> gpui::AnyElement {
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
            div()
                .min_w(px(cw))
                .flex_basis(px(cw))
                .flex_grow(cw)
                .flex_shrink_0()
                .overflow_hidden()
                .px_2()
                .when(c_ix + 1 < col_count, |d| {
                    d.border_r_1().border_color(border)
                })
                .truncate()
                .text_color(if is_null { muted } else { fg })
                .child(cell.to_string())
        }))
        .into_any_element()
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
    let metas: Vec<ColumnMeta> = tab
        .columns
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
    let col_count = tab.columns.len();
    let parsed_rows: Vec<Vec<SqlValue>> = tab
        .rows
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

fn apply_close_other_tabs(tabs: &mut Vec<ResultTab>, active_ix: &mut usize, keep_tab_id: u64) {
    tabs.retain(|t| t.id == keep_tab_id || t.pinned);
    *active_ix = tabs
        .iter()
        .position(|t| t.id == keep_tab_id)
        .unwrap_or_else(|| tabs.len().saturating_sub(1));
}

fn apply_close_tabs_to_right(tabs: &mut Vec<ResultTab>, active_ix: &mut usize, anchor_tab_id: u64) {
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

fn apply_close_unpinned_tabs(tabs: &mut Vec<ResultTab>, active_ix: &mut usize) {
    tabs.retain(|t| t.pinned);
    if *active_ix >= tabs.len() {
        *active_ix = tabs.len().saturating_sub(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tab(id: u64, pinned: bool) -> ResultTab {
        ResultTab {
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
            source_tab_id: None,
        }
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
