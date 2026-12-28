//! DataGrip-style Schema Selector (`N of M`) modal.
//!
//! Lets users search and explicitly choose which schemas are shown in the
//! Database Explorer and introspected — preventing unwanted multi-schema scans
//! and keeping Production servers completely spike-free.

use crate::theme::{brutal_ink, hex_to_hsla, tabular_nums};
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, UniformListScrollHandle, Window, div, prelude::FluentBuilder as _, px,
    uniform_list,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use rudmes_core::{DataSourceConfig, EnvironmentTag, IntrospectionLevel};
use rudmes_storage::{CachedSchema, CatalogStore};
use std::collections::HashSet;
use std::rc::Rc;

pub type ApplySchemaSelectionCb = Rc<dyn Fn(HashSet<String>, bool, &mut Window, &mut App)>;
pub type FetchSchemasCb = Rc<
    dyn Fn(
        DataSourceConfig,
        Box<dyn FnOnce(Result<Vec<CachedSchema>, String>, &mut App) + 'static>,
        &mut App,
    ),
>;

struct SchemaPickerView {
    focus_handle: FocusHandle,
    config: DataSourceConfig,
    schemas: Vec<CachedSchema>,
    selected: HashSet<String>,
    filtered_indices: Vec<usize>,
    filter_input: Entity<InputState>,
    filter_text: String,
    fetching: bool,
    status_note: Option<String>,
    scroll_handle: UniformListScrollHandle,
    on_fetch: Option<FetchSchemasCb>,
    _sub: Subscription,
}

impl std::fmt::Debug for SchemaPickerView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SchemaPickerView")
            .field("schemas", &self.schemas.len())
            .field("selected", &self.selected.len())
            .finish_non_exhaustive()
    }
}

impl Focusable for SchemaPickerView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl SchemaPickerView {
    fn new(
        config: DataSourceConfig,
        schemas: Vec<CachedSchema>,
        on_fetch: Option<FetchSchemasCb>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let selected: HashSet<String> = schemas
            .iter()
            .filter(|s| !s.hidden)
            .map(|s| s.schema_name.clone())
            .collect();
        let filter_input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter schemas…"));
        let sub = cx.subscribe(&filter_input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.filter_text = input.read(cx).value().to_string();
                this.rebuild_filter();
                cx.notify();
            }
        });
        let filtered_indices = (0..schemas.len()).collect();
        filter_input.read(cx).focus_handle(cx).focus(window, cx);

        let mut view = Self {
            focus_handle: cx.focus_handle(),
            config,
            schemas,
            selected,
            filtered_indices,
            filter_input,
            filter_text: String::new(),
            fetching: false,
            status_note: None,
            scroll_handle: UniformListScrollHandle::new(),
            on_fetch,
            _sub: sub,
        };
        if view.schemas.is_empty() {
            view.trigger_fetch(cx);
        }
        view
    }

    fn rebuild_filter(&mut self) {
        let needle = self.filter_text.trim().to_ascii_lowercase();
        self.filtered_indices = self
            .schemas
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                needle.is_empty() || s.schema_name.to_ascii_lowercase().contains(&needle)
            })
            .map(|(i, _)| i)
            .collect();
    }

    fn toggle(&mut self, name: &str, cx: &mut Context<Self>) {
        if !self.selected.remove(name) {
            self.selected.insert(name.to_string());
        }
        cx.notify();
    }

    fn select_filtered(&mut self, cx: &mut Context<Self>) {
        for &ix in &self.filtered_indices {
            if let Some(s) = self.schemas.get(ix) {
                self.selected.insert(s.schema_name.clone());
            }
        }
        cx.notify();
    }

    fn clear_filtered(&mut self, cx: &mut Context<Self>) {
        for &ix in &self.filtered_indices {
            if let Some(s) = self.schemas.get(ix) {
                self.selected.remove(&s.schema_name);
            }
        }
        cx.notify();
    }

    fn select_default_only(&mut self, cx: &mut Context<Self>) {
        self.selected.clear();
        if let Some(db) = self
            .config
            .database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            for s in &self.schemas {
                if s.schema_name.eq_ignore_ascii_case(db) {
                    self.selected.insert(s.schema_name.clone());
                }
            }
        }
        cx.notify();
    }

    fn trigger_fetch(&mut self, cx: &mut Context<Self>) {
        let Some(cb) = self.on_fetch.clone() else {
            return;
        };
        if self.fetching {
            return;
        }
        self.fetching = true;
        self.status_note = Some("Fetching schema names (lightweight SCHEMATA query)…".into());
        cx.notify();
        let cfg = self.config.clone();
        let weak = cx.weak_entity();
        cb(
            cfg,
            Box::new(move |res, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.fetching = false;
                    match res {
                        Ok(fresh) => {
                            let count = fresh.len();
                            this.schemas = fresh;
                            this.selected = this
                                .schemas
                                .iter()
                                .filter(|s| !s.hidden)
                                .map(|s| s.schema_name.clone())
                                .collect();
                            this.rebuild_filter();
                            this.status_note = Some(format!(
                                "Loaded {count} schema name(s) — 0 tables scanned on server"
                            ));
                        }
                        Err(err) => {
                            this.status_note = Some(format!("Fetch failed: {err}"));
                        }
                    }
                    cx.notify();
                });
            }),
            cx,
        );
    }

    fn selected_snapshot(&self) -> HashSet<String> {
        self.selected.clone()
    }
}

impl Render for SchemaPickerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let is_dark = theme.mode.is_dark();
        let ink = brutal_ink(is_dark);
        let mono = theme.mono_font_family.clone();
        let total = self.schemas.len();
        let selected_count = self.selected.len();
        let visible_filtered = self.filtered_indices.len();
        let is_prod = self.config.env_tag.is_production();
        let has_default_db = self
            .config
            .database
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let default_db_lower = self
            .config
            .database
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        let badge_fg = hex_to_hsla(if is_dark {
            self.config.env_tag.dark_fg_hex()
        } else {
            self.config.env_tag.light_fg_hex()
        });
        let badge_bg = hex_to_hsla(if is_dark {
            self.config.env_tag.dark_bg_hex()
        } else {
            self.config.env_tag.light_bg_hex()
        });
        let show_env_badge = !matches!(self.config.env_tag, EnvironmentTag::Local);

        v_flex()
            .w_full()
            .gap_2()
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .truncate()
                            .child(self.config.name.clone()),
                    )
                    .when(show_env_badge, |this| {
                        this.child(
                            div()
                                .px_1()
                                .rounded_sm()
                                .bg(badge_bg)
                                .text_color(badge_fg)
                                .text_size(px(9.5))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(self.config.env_tag.label().to_string()),
                        )
                    })
                    .child(
                        div()
                            .ml_auto()
                            .text_xs()
                            .font_features(tabular_nums())
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme.primary)
                            .child(format!("{selected_count} of {total} selected")),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.filter_input).xsmall()),
                    )
                    .child(
                        Button::new("sp-all")
                            .outline()
                            .xsmall()
                            .border_1()
                            .border_color(ink)
                            .label("All")
                            .tooltip("Select all matching schemas")
                            .on_click(cx.listener(|this, _, _, cx| this.select_filtered(cx))),
                    )
                    .child(
                        Button::new("sp-none")
                            .outline()
                            .xsmall()
                            .border_1()
                            .border_color(ink)
                            .label("None")
                            .tooltip("Deselect all matching schemas")
                            .on_click(cx.listener(|this, _, _, cx| this.clear_filtered(cx))),
                    )
                    .when(has_default_db, |this| {
                        this.child(
                            Button::new("sp-default")
                                .outline()
                                .xsmall()
                                .border_1()
                                .border_color(ink)
                                .label("Default")
                                .tooltip("Select only the configured default database")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.select_default_only(cx);
                                })),
                        )
                    })
                    .when(self.on_fetch.is_some(), |this| {
                        this.child(
                            Button::new("sp-fetch")
                                .outline()
                                .xsmall()
                                .border_1()
                                .border_color(ink)
                                .icon(Icon::empty().path("icons/refresh-cw.svg"))
                                .label(if self.fetching { "Fetching…" } else { "Fetch" })
                                .tooltip(
                                    "Fetch latest schema names only (lightweight SCHEMATA query)",
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.trigger_fetch(cx))),
                        )
                    }),
            )
            .when_some(self.status_note.clone(), |this, note| {
                this.child(
                    div()
                        .text_size(px(10.5))
                        .text_color(theme.muted_foreground)
                        .child(note),
                )
            })
            .when(is_prod && selected_count > 15, |this| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .border_1()
                        .border_color(theme.warning)
                        .text_size(px(10.5))
                        .text_color(theme.warning)
                        .child(format!(
                            "PROD notice: {selected_count} schemas selected. Rudmes still lazy-loads table details on expand to protect the Production server."
                        )),
                )
            })
            .child(
                div()
                    .w_full()
                    .h(px(330.0))
                    .rounded_sm()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .overflow_hidden()
                    .child(if visible_filtered == 0 {
                        div()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(if self.fetching {
                                "Fetching schema names…"
                            } else if total == 0 {
                                "No schemas cached yet — click Fetch to load schema names."
                            } else {
                                "No schemas match your filter."
                            })
                            .into_any_element()
                    } else {
                        uniform_list(
                            "schema-picker-list",
                            visible_filtered,
                            cx.processor(
                                move |this, range: std::ops::Range<usize>, _window, cx| {
                                let theme = cx.theme();
                                let fg = theme.foreground;
                                let muted = theme.muted_foreground;
                                let hover_bg = theme.muted;
                                let primary = theme.primary;
                                let primary_fg = theme.primary_foreground;
                                let border_col = theme.border;
                                let mono_f = mono.clone();
                                let def_db = default_db_lower.clone();

                                range
                                    .map(|row_ix| {
                                        let Some(&schema_ix) = this.filtered_indices.get(row_ix)
                                        else {
                                            return div().h(px(28.0)).into_any_element();
                                        };
                                        let Some(s) = this.schemas.get(schema_ix) else {
                                            return div().h(px(28.0)).into_any_element();
                                        };
                                        let checked = this.selected.contains(&s.schema_name);
                                        let is_default = def_db.as_deref().is_some_and(|d| {
                                            s.schema_name.eq_ignore_ascii_case(d)
                                        });
                                        let level_tag = match s.level {
                                            IntrospectionLevel::Level2 => Some("L2"),
                                            IntrospectionLevel::Level3 => Some("L3"),
                                            _ => None,
                                        };
                                        let name_click = s.schema_name.clone();
                                        let name_disp = s.schema_name.clone();

                                        h_flex()
                                            .id(SharedString::from(format!("sp-row-{row_ix}")))
                                            .h(px(28.0))
                                            .w_full()
                                            .px_2()
                                            .gap_2()
                                            .items_center()
                                            .cursor_pointer()
                                            .hover(|st| st.bg(hover_bg))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.toggle(&name_click, cx);
                                            }))
                                            .child(
                                                div()
                                                    .w(px(14.0))
                                                    .h(px(14.0))
                                                    .flex_shrink_0()
                                                    .rounded(px(2.0))
                                                    .border_1()
                                                    .border_color(if checked {
                                                        primary
                                                    } else {
                                                        border_col
                                                    })
                                                    .when(checked, |d| d.bg(primary))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_size(px(10.0))
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .text_color(primary_fg)
                                                    .child(if checked { "✓" } else { "" }),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .text_xs()
                                                    .font_family(mono_f.clone())
                                                    .text_color(if checked { fg } else { muted })
                                                    .truncate()
                                                    .child(name_disp),
                                            )
                                            .when(is_default, |r| {
                                                r.child(
                                                    div()
                                                        .px_1()
                                                        .rounded_sm()
                                                        .bg(hover_bg)
                                                        .text_size(px(9.5))
                                                        .text_color(primary)
                                                        .child("default"),
                                                )
                                            })
                                            .when_some(level_tag, |r, tag| {
                                                r.child(
                                                    div()
                                                        .px_1()
                                                        .rounded_sm()
                                                        .bg(hover_bg)
                                                        .text_size(px(9.5))
                                                        .text_color(muted)
                                                        .child(tag),
                                                )
                                            })
                                            .into_any_element()
                                    })
                                    .collect()
                            }),
                        )
                        .size_full()
                        .track_scroll(&self.scroll_handle)
                        .into_any_element()
                    }),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme.muted_foreground)
                    .child("Only selected schemas appear in Explorer & get introspected — unselected schemas put 0 load on the DB server."),
            )
    }
}

/// Opens the DataGrip-style Schema Selector dialog (`Select Schemas…`).
pub fn open_schema_picker_dialog(
    config: DataSourceConfig,
    catalog: Option<CatalogStore>,
    on_fetch: Option<FetchSchemasCb>,
    on_apply: ApplySchemaSelectionCb,
    window: &mut Window,
    cx: &mut App,
) {
    let initial_schemas = catalog
        .as_ref()
        .and_then(|c| c.list_schemas(config.id).ok())
        .unwrap_or_default();

    let view = cx.new(|cx| SchemaPickerView::new(config, initial_schemas, on_fetch, window, cx));

    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme();
        let ink = brutal_ink(theme.mode.is_dark());
        let view_apply = view.clone();
        let view_sync = view.clone();
        let cb_apply = on_apply.clone();
        let cb_sync = on_apply.clone();

        dialog
            .title("Select Schemas")
            .width(px(560.0))
            .child(view.clone())
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("sp-cancel")
                            .ghost()
                            .xsmall()
                            .label("Cancel")
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    )
                    .child(
                        Button::new("sp-apply")
                            .outline()
                            .xsmall()
                            .border_1()
                            .border_color(ink)
                            .label("Apply")
                            .on_click(move |_, w, cx| {
                                let picked = view_apply.read(cx).selected_snapshot();
                                w.close_dialog(cx);
                                cb_apply(picked, false, w, cx);
                            }),
                    )
                    .child(
                        Button::new("sp-apply-sync")
                            .primary()
                            .xsmall()
                            .border_1()
                            .border_color(ink)
                            .icon(Icon::empty().path("icons/refresh-cw.svg"))
                            .label("Apply & Sync")
                            .on_click(move |_, w, cx| {
                                let picked = view_sync.read(cx).selected_snapshot();
                                w.close_dialog(cx);
                                cb_sync(picked, true, w, cx);
                            }),
                    ),
            )
    });
}
