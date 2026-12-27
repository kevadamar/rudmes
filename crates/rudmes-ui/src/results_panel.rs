//! Bottom-drawer Query Results panel (`P2-09`) supporting multiple result tabs,
//! Pin/Rename tab, separate exec/fetch timings, affected rows, and error-to-line jump.

use crate::theme::{brutal_ink, brutal_shadow, brutal_tint, tabular_nums};
use gpui::{
    App, AppContext as _, Axis, Context, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled, UniformListScrollHandle, Window, div,
    prelude::FluentBuilder as _, px, uniform_list,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::dock::{BasePanel, Panel, PanelEvent};
use gpui_component::input::{Input, InputState};
use gpui_component::scroll::{ScrollableMask, Scrollbar};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{
    Disableable as _, Icon, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use rudmes_core::{DataSourceConfig, ErrorLocation, SqlValue};
use std::rc::Rc;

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
    pub fn push_result(&mut self, mut tab: ResultTab, cx: &mut Context<Self>) -> u64 {
        let assigned_id = self.next_id;
        tab.id = assigned_id;
        self.next_id += 1;

        if let Some(pos) = self.tabs.iter().position(|t| !t.pinned) {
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

    fn close_tab(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.tabs.len() {
            self.tabs.remove(ix);
            if self.active_ix >= self.tabs.len() {
                self.active_ix = self.tabs.len().saturating_sub(1);
            }
            cx.notify();
        }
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
        let refresh_cb = self.on_refresh_tab.clone();

        let tab_strip = h_flex()
            .w_full()
            .px_2()
            .py_1()
            .gap_1()
            .border_b_2()
            .border_color(ink)
            .bg(theme.tab_bar)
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
            .children(self.tabs.iter().enumerate().map(|(ix, t)| {
                let is_active = ix == self.active_ix;
                let lbl = if t.pinned {
                    format!("[PIN] {}", t.title)
                } else {
                    t.title.clone()
                };
                h_flex()
                    .gap_0p5()
                    .items_center()
                    .child(
                        Button::new(SharedString::from(format!("res-tab-{ix}")))
                            .xsmall()
                            .ghost()
                            .selected(is_active)
                            .label(lbl)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.active_ix = ix;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("res-pin-{ix}")))
                            .xsmall()
                            .ghost()
                            .icon(Icon::empty().path(if t.pinned {
                                "icons/star-fill.svg"
                            } else {
                                "icons/star.svg"
                            }))
                            .tooltip("Pin / Unpin result tab")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_pin(ix, cx);
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("res-cls-{ix}")))
                            .xsmall()
                            .ghost()
                            .icon(Icon::empty().path("icons/close.svg"))
                            .tooltip("Close result tab")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.close_tab(ix, cx);
                            })),
                    )
            }))
            .child(
                h_flex()
                    .ml_auto()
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
        let row_count = rows.len();
        let col_width = 150.0_f32;
        let total_w = (cols.len() as f32 * col_width).max(col_width);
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
            .children(cols.iter().map(|c| {
                div()
                    .w(px(col_width))
                    .flex_shrink_0()
                    .px_2()
                    .border_r_1()
                    .border_color(border)
                    .truncate()
                    .child(c.clone())
            }));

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
                                    .min_w_full()
                                    .w(px(total_w))
                                    .child(header)
                                    .child(
                                        div().flex_1().min_h_0().w_full().child(
                                            uniform_list(
                                                "rudmes-results-rows",
                                                row_count,
                                                move |range, _, _| {
                                                    range
                                                        .map(|r_ix| {
                                                            let Some(row) = rows.get(r_ix) else {
                                                                return div()
                                                                    .h(px(22.0))
                                                                    .into_any_element();
                                                            };
                                                            h_flex()
                                                                .id(SharedString::from(format!(
                                                                    "res-r-{r_ix}"
                                                                )))
                                                                .h(px(22.0))
                                                                .w_full()
                                                                .border_b_1()
                                                                .border_color(border)
                                                                .when(r_ix % 2 == 1, |s| {
                                                                    s.bg(surface_alt)
                                                                })
                                                                .font_family(mono.clone())
                                                                .font_features(tabular_nums())
                                                                .text_xs()
                                                                .children(row.iter().map(|cell| {
                                                                    let is_null = cell == "NULL";
                                                                    div()
                                                                        .w(px(col_width))
                                                                        .flex_shrink_0()
                                                                        .px_2()
                                                                        .border_r_1()
                                                                        .border_color(border)
                                                                        .truncate()
                                                                        .text_color(if is_null {
                                                                            muted
                                                                        } else {
                                                                            fg
                                                                        })
                                                                        .child(cell.clone())
                                                                }))
                                                                .into_any_element()
                                                        })
                                                        .collect::<Vec<_>>()
                                                },
                                            )
                                            .track_scroll(&self.scroll_handle)
                                            .size_full(),
                                        ),
                                    ),
                            ),
                    )
                    .child(ScrollableMask::new(Axis::Horizontal, &self.h_scroll_handle))
                    .child(Scrollbar::horizontal(&self.h_scroll_handle))
                    .child(Scrollbar::vertical(&self.scroll_handle)),
            )
            .into_any_element()
    }
}
