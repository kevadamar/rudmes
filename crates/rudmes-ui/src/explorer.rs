//! Virtualized Database Explorer Tree (`P1-15`) reading on-demand from `catalog.db`.

use crate::actions::{NewConnection, SHORTCUT_NEW_CONNECTION, TryDemoDb, tooltip_with_shortcut};
use crate::theme::{brutal_ink, brutal_shadow, brutal_tint, hex_to_hsla, tabular_nums};
use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement as _, Styled, Subscription, UniformListScrollHandle, Window, div,
    prelude::FluentBuilder as _, px, uniform_list,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::dock::{BasePanel, Panel, PanelEvent};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Icon, Sizable as _, h_flex, v_flex};
use regex::Regex;
use rudmes_core::{DataSourceConfig, DataSourceId, EnvironmentTag, IntrospectionLevel, ObjectKind};
use rudmes_storage::{CachedObject, CatalogStore, DataSourceScope};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

/// Flattened visible row rendered by `uniform_list` (O(visible rows)).
#[derive(Debug, Clone)]
pub enum ExplorerRow {
    Folder {
        name: String,
        depth: usize,
        count: usize,
        expanded: bool,
    },
    DataSource {
        scope: DataSourceScope,
        config: Box<DataSourceConfig>,
        depth: usize,
        expanded: bool,
        object_count: u64,
        visible_schemas: usize,
        total_schemas: usize,
        connected: bool,
        introspecting: bool,
    },
    EmptySchemasHint {
        config: Box<DataSourceConfig>,
        total_schemas: usize,
        depth: usize,
    },
    Schema {
        ds_id: DataSourceId,
        config: Box<DataSourceConfig>,
        schema_name: String,
        depth: usize,
        expanded: bool,
        hidden: bool,
        level: IntrospectionLevel,
        syncing: bool,
    },
    Object {
        object: CachedObject,
        depth: usize,
    },
}

pub type RefreshDsCb = Rc<dyn Fn(DataSourceConfig, &mut Window, &mut App)>;
pub type EditDsCb = Rc<dyn Fn(DataSourceScope, DataSourceConfig, &mut Window, &mut App)>;
pub type DeleteDsCb = Rc<dyn Fn(DataSourceId, &mut Window, &mut App)>;
pub type DisconnectDsCb = Rc<dyn Fn(DataSourceId, &mut Window, &mut App)>;
pub type NewConsoleCb = Rc<dyn Fn(DataSourceConfig, Option<String>, &mut Window, &mut App)>;
pub type ForgetSchemaCb = Rc<dyn Fn(DataSourceId, String, &mut Window, &mut App)>;
pub type QuickDocCb = Rc<dyn Fn(i64, &mut Window, &mut App)>;
pub type SelectObjectCb = Rc<dyn Fn(i64, &mut App)>;
pub type JumpToDataCb = Rc<dyn Fn(i64, &mut Window, &mut App)>;
pub type GenerateSelectCb = Rc<dyn Fn(i64, &mut Window, &mut App)>;
pub type ModifyTableCb = Rc<dyn Fn(i64, &mut Window, &mut App)>;
pub type IsConnectedCb = Arc<dyn Fn(DataSourceId) -> bool + Send + Sync>;
pub type ExpandSchemaCb = Rc<dyn Fn(DataSourceConfig, String, &mut App)>;
pub type SelectSchemasCb = Rc<dyn Fn(DataSourceConfig, &mut Window, &mut App)>;
pub type DumpSqlCb =
    Rc<dyn Fn(DataSourceConfig, Option<String>, Vec<String>, &mut Window, &mut App)>;

/// Callback bundle wired by [`crate::WorkspaceShell`] for Explorer actions.
#[derive(Clone, Default)]
pub struct ExplorerCallbacks {
    pub on_refresh_ds: Option<RefreshDsCb>,
    pub on_select_schemas: Option<SelectSchemasCb>,
    pub on_dump_sql: Option<DumpSqlCb>,
    pub on_edit_ds: Option<EditDsCb>,
    pub on_delete_ds: Option<DeleteDsCb>,
    pub on_disconnect_ds: Option<DisconnectDsCb>,
    pub on_new_console: Option<NewConsoleCb>,
    pub on_forget_schema: Option<ForgetSchemaCb>,
    pub on_quick_doc: Option<QuickDocCb>,
    pub on_jump_to_data: Option<JumpToDataCb>,
    pub on_generate_select: Option<GenerateSelectCb>,
    pub on_modify_table: Option<ModifyTableCb>,
    pub on_select_object: Option<SelectObjectCb>,
    pub is_connected: Option<IsConnectedCb>,
    pub is_introspecting: Option<IsConnectedCb>,
    pub on_expand_schema: Option<ExpandSchemaCb>,
}

impl std::fmt::Debug for ExplorerCallbacks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExplorerCallbacks").finish_non_exhaustive()
    }
}

/// Virtualized Database Explorer panel backed by disk-cached `CatalogStore`.
pub struct ExplorerPanel {
    focus_handle: FocusHandle,
    catalog: Option<CatalogStore>,
    data_sources: Vec<(DataSourceScope, DataSourceConfig)>,
    expanded_folders: HashSet<String>,
    expanded_ds: HashSet<DataSourceId>,
    expanded_schemas: HashSet<(DataSourceId, String)>,
    syncing_ds: HashSet<DataSourceId>,
    syncing_schemas: HashSet<(DataSourceId, String)>,
    schema_counts: HashMap<DataSourceId, (usize, usize)>,
    show_hidden_schemas: bool,
    filter_input: Entity<InputState>,
    filter_text: String,
    filter_debounce_task: Option<gpui::Task<()>>,
    rows: Vec<ExplorerRow>,
    selected_object_id: Option<i64>,
    scroll_handle: UniformListScrollHandle,
    callbacks: ExplorerCallbacks,
    _sub: Subscription,
}

impl std::fmt::Debug for ExplorerPanel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExplorerPanel")
            .field("rows", &self.rows.len())
            .field("data_sources", &self.data_sources.len())
            .finish_non_exhaustive()
    }
}

impl ExplorerPanel {
    /// Creates a new virtualized Database Explorer panel.
    pub fn new(
        catalog: Option<CatalogStore>,
        callbacks: ExplorerCallbacks,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter_input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter objects…"));
        let sub = cx.subscribe(&filter_input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let next = input.read(cx).value().to_string();
                this.filter_text = next;
                this.filter_debounce_task = Some(cx.spawn(async move |weak, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(120))
                        .await;
                    let _ = weak.update(cx, |this, cx| {
                        this.rebuild_rows();
                        cx.notify();
                    });
                }));
            }
        });

        Self {
            focus_handle: cx.focus_handle(),
            catalog,
            data_sources: Vec::new(),
            expanded_folders: HashSet::new(),
            expanded_ds: HashSet::new(),
            expanded_schemas: HashSet::new(),
            syncing_ds: HashSet::new(),
            syncing_schemas: HashSet::new(),
            schema_counts: HashMap::new(),
            show_hidden_schemas: false,
            filter_input,
            filter_text: String::new(),
            filter_debounce_task: None,
            rows: Vec::new(),
            selected_object_id: None,
            scroll_handle: UniformListScrollHandle::new(),
            callbacks,
            _sub: sub,
        }
    }

    /// Replaces the displayed data source list and refreshes visible rows from disk cache.
    ///
    /// Keeps folders, data sources, and schemas collapsed by default unless the user
    /// explicitly expanded them.
    pub fn set_data_sources(
        &mut self,
        sources: Vec<(DataSourceScope, DataSourceConfig)>,
        cx: &mut Context<Self>,
    ) {
        self.data_sources = sources;
        self.schema_counts.clear();
        self.rebuild_rows();
        cx.notify();
    }

    /// Reloads cached catalog counts and visible rows without auto-expanding
    /// data sources or schemas (preserving the user's current expand state).
    pub fn reload_catalog(&mut self, cx: &mut Context<Self>) {
        self.schema_counts.clear();
        self.rebuild_rows();
        cx.notify();
    }

    /// Marks a data source as actively introspecting so the `Syncing…` badge
    /// updates immediately without waiting for the background worker to start.
    pub fn set_ds_syncing(&mut self, ds_id: DataSourceId, syncing: bool, cx: &mut Context<Self>) {
        let changed = if syncing {
            self.syncing_ds.insert(ds_id)
        } else {
            self.syncing_ds.remove(&ds_id)
        };
        if changed {
            self.rebuild_rows();
            cx.notify();
        }
    }

    /// Marks an individual schema as loading Level-2 metadata on demand.
    pub fn set_schema_syncing(
        &mut self,
        ds_id: DataSourceId,
        schema_name: &str,
        syncing: bool,
        cx: &mut Context<Self>,
    ) {
        let key = (ds_id, schema_name.to_string());
        let changed = if syncing {
            self.syncing_schemas.insert(key)
        } else {
            self.syncing_schemas.remove(&key)
        };
        if changed {
            self.rebuild_rows();
            cx.notify();
        }
    }

    /// Filters and focuses an object matching `name` from the active SQL editor (`P2-15`).
    pub fn focus_object_by_name(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.filter_text = name.to_string();
        let val = self.filter_text.clone();
        self.filter_input
            .update(cx, |s, cx| s.set_value(val, window, cx));
        self.rebuild_rows();
        cx.notify();
    }

    /// Currently highlighted catalog object ID (for `Ctrl+J` Quick Doc).
    #[must_use]
    pub const fn selected_object_id(&self) -> Option<i64> {
        self.selected_object_id
    }

    /// Reloads visible tree rows from `catalog.db` on demand.
    pub fn rebuild_rows(&mut self) {
        let mut out = Vec::new();
        let regex = if self.filter_text.trim().is_empty() {
            None
        } else {
            Regex::new(&format!("(?i){}", self.filter_text.trim()))
                .or_else(|_| Regex::new(&format!("(?i){}", regex::escape(self.filter_text.trim()))))
                .ok()
        };

        let mut folders: BTreeMap<Option<String>, Vec<(DataSourceScope, DataSourceConfig)>> =
            BTreeMap::new();
        for item in &self.data_sources {
            let key = item.1.folder.clone().filter(|f| !f.trim().is_empty());
            folders.entry(key).or_default().push(item.clone());
        }

        for (folder, mut items) in folders {
            items.sort_by_key(|a| a.1.name.to_lowercase());
            let base_depth = if let Some(ref fname) = folder {
                let expanded = self.expanded_folders.contains(fname);
                out.push(ExplorerRow::Folder {
                    name: fname.clone(),
                    depth: 0,
                    count: items.len(),
                    expanded,
                });
                if !expanded {
                    continue;
                }
                1
            } else {
                0
            };

            for (scope, cfg) in items {
                let ds_id = cfg.id;
                let expanded = self.expanded_ds.contains(&ds_id) || regex.is_some();
                let (visible_schemas, total_schemas) =
                    if let Some(&cached) = self.schema_counts.get(&ds_id) {
                        cached
                    } else {
                        let counts = self
                            .catalog
                            .as_ref()
                            .and_then(|c| c.count_schemas(ds_id).ok())
                            .unwrap_or((0, 0));
                        self.schema_counts.insert(ds_id, counts);
                        counts
                    };
                // Avoid scanning 1M+ `db_objects` rows via `COUNT(*)` when schema counts
                // are already displayed (`N/M`). Only count objects for schema-less DBs.
                let object_count = if total_schemas == 0 {
                    self.catalog
                        .as_ref()
                        .and_then(|c| c.count_objects(ds_id).ok())
                        .unwrap_or(0)
                } else {
                    0
                };
                let connected = self
                    .callbacks
                    .is_connected
                    .as_ref()
                    .is_some_and(|f| f(ds_id));
                let introspecting = self.syncing_ds.contains(&ds_id)
                    || self
                        .callbacks
                        .is_introspecting
                        .as_ref()
                        .is_some_and(|f| f(ds_id));

                out.push(ExplorerRow::DataSource {
                    scope,
                    config: Box::new(cfg.clone()),
                    depth: base_depth,
                    expanded,
                    object_count,
                    visible_schemas,
                    total_schemas,
                    connected,
                    introspecting,
                });

                if !expanded {
                    continue;
                }
                let Some(catalog) = &self.catalog else {
                    continue;
                };

                // When expanded with 0 visible schemas (DataGrip-style schema selection),
                // show a friendly clickable prompt to pick schemas instead of an empty void.
                if regex.is_none()
                    && !self.show_hidden_schemas
                    && visible_schemas == 0
                    && total_schemas > 0
                {
                    out.push(ExplorerRow::EmptySchemasHint {
                        config: Box::new(cfg.clone()),
                        total_schemas,
                        depth: base_depth + 1,
                    });
                    continue;
                }

                // Read ONLY visible schemas using the covering `idx_schemas_ds_hidden` index
                // instead of scanning thousands of hidden tenant schemas.
                let schemas = if self.show_hidden_schemas {
                    catalog.list_schemas(ds_id).unwrap_or_default()
                } else {
                    catalog
                        .list_visible_schemas(ds_id, None)
                        .unwrap_or_default()
                };

                // When filtering, use indexed FTS5 (`< 2 ms` even on 1M+ cached objects)
                // for plain substrings instead of a full-table `LIKE '%...%'` scan.
                let filtered_by_schema: Option<BTreeMap<String, Vec<CachedObject>>> =
                    if let Some(ref re) = regex {
                        let trimmed = self.filter_text.trim();
                        let is_plain = !trimmed.contains(|c: char| {
                            matches!(
                                c,
                                '.' | '*'
                                    | '+'
                                    | '?'
                                    | '['
                                    | ']'
                                    | '('
                                    | ')'
                                    | '|'
                                    | '^'
                                    | '$'
                                    | '\\'
                            )
                        });
                        let mut grouped: BTreeMap<String, Vec<CachedObject>> = BTreeMap::new();
                        if is_plain && !trimmed.is_empty() {
                            for hit in catalog
                                .search_objects(trimmed, Some(ds_id), 300)
                                .unwrap_or_default()
                            {
                                if re.is_match(&hit.object_name) {
                                    grouped.entry(hit.schema_name.clone()).or_default().push(
                                        CachedObject {
                                            id: hit.object_id,
                                            data_source_id: hit.data_source_id,
                                            catalog_name: String::new(),
                                            schema_name: hit.schema_name,
                                            name: hit.object_name,
                                            kind: hit.kind,
                                            row_estimate: None,
                                            comment: None,
                                            ddl_source: None,
                                            level: IntrospectionLevel::Level1,
                                        },
                                    );
                                }
                            }
                        } else {
                            let matched = catalog
                                .list_objects(ds_id, None, None, 1_000)
                                .unwrap_or_default();
                            for obj in matched {
                                if re.is_match(&obj.name) {
                                    grouped
                                        .entry(obj.schema_name.clone())
                                        .or_default()
                                        .push(obj);
                                }
                            }
                        }
                        Some(grouped)
                    } else {
                        None
                    };

                for s in schemas {
                    if s.hidden && !self.show_hidden_schemas {
                        continue;
                    }
                    let schema_expanded = self
                        .expanded_schemas
                        .contains(&(ds_id, s.schema_name.clone()))
                        || regex.is_some();

                    let objs = if let Some(ref grouped) = filtered_by_schema {
                        grouped.get(&s.schema_name).cloned().unwrap_or_default()
                    } else if schema_expanded {
                        catalog
                            .list_objects(ds_id, Some(&s.schema_name), None, 2000)
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };

                    if regex.is_some() && objs.is_empty() {
                        continue;
                    }

                    let syncing = self
                        .syncing_schemas
                        .contains(&(ds_id, s.schema_name.clone()));

                    out.push(ExplorerRow::Schema {
                        ds_id,
                        config: Box::new(cfg.clone()),
                        schema_name: s.schema_name.clone(),
                        depth: base_depth + 1,
                        expanded: schema_expanded,
                        hidden: s.hidden,
                        level: s.level,
                        syncing,
                    });

                    if schema_expanded {
                        for object in objs {
                            out.push(ExplorerRow::Object {
                                object,
                                depth: base_depth + 2,
                            });
                        }
                    }
                }
            }
        }

        self.rows = out;
    }

    fn collapse_all(&mut self, cx: &mut Context<Self>) {
        self.expanded_folders.clear();
        self.expanded_ds.clear();
        self.expanded_schemas.clear();
        self.rebuild_rows();
        cx.notify();
    }

    fn toggle_folder(&mut self, name: &str, cx: &mut Context<Self>) {
        if !self.expanded_folders.remove(name) {
            self.expanded_folders.insert(name.to_string());
        }
        self.rebuild_rows();
        cx.notify();
    }

    fn toggle_ds(&mut self, ds_id: DataSourceId, cx: &mut Context<Self>) {
        if !self.expanded_ds.remove(&ds_id) {
            self.expanded_ds.insert(ds_id);
        }
        self.rebuild_rows();
        cx.notify();
    }

    fn toggle_schema(
        &mut self,
        ds_id: DataSourceId,
        cfg: DataSourceConfig,
        schema_name: &str,
        level: IntrospectionLevel,
        cx: &mut Context<Self>,
    ) {
        let key = (ds_id, schema_name.to_string());
        let now_expanded = if !self.expanded_schemas.remove(&key) {
            self.expanded_schemas.insert(key);
            true
        } else {
            false
        };
        if now_expanded
            && matches!(level, IntrospectionLevel::Level1)
            && let Some(cb) = self.callbacks.on_expand_schema.clone()
        {
            cb(cfg, schema_name.to_string(), cx);
        }
        self.rebuild_rows();
        cx.notify();
    }

    fn render_row(&self, ix: usize, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let is_dark = theme.mode.is_dark();
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let hover_bg = theme.muted;
        let success = theme.success;
        let mono = theme.mono_font_family.clone();

        let Some(row) = self.rows.get(ix).cloned() else {
            return div().h(px(26.0)).into_any_element();
        };

        match row {
            ExplorerRow::Folder {
                name,
                depth,
                count,
                expanded,
            } => {
                let chevron = if expanded {
                    "icons/chevron-down.svg"
                } else {
                    "icons/chevron-right.svg"
                };
                let name_click = name.clone();
                let name_menu = name.clone();
                let weak_self = cx.weak_entity();
                h_flex()
                    .id(SharedString::from(format!("exp-folder-{ix}")))
                    .h(px(26.0))
                    .w_full()
                    .pl(px(8.0 + (depth as f32) * 14.0))
                    .pr_2()
                    .gap_1p5()
                    .items_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_folder(&name_click, cx);
                    }))
                    .context_menu(move |menu, _, _| {
                        let w_toggle = weak_self.clone();
                        let w_collapse = weak_self.clone();
                        let folder_toggle = name_menu.clone();
                        menu.label(name_menu.clone())
                            .item(
                                PopupMenuItem::new(if expanded {
                                    "Collapse Folder"
                                } else {
                                    "Expand Folder"
                                })
                                .icon(Icon::empty().path(chevron))
                                .on_click(move |_, _, cx| {
                                    let _ = w_toggle.update(cx, |this, cx| {
                                        this.toggle_folder(&folder_toggle, cx);
                                    });
                                }),
                            )
                            .item(
                                PopupMenuItem::new("Collapse All")
                                    .icon(Icon::empty().path("icons/chevrons-down-up.svg"))
                                    .on_click(move |_, _, cx| {
                                        let _ =
                                            w_collapse.update(cx, |this, cx| this.collapse_all(cx));
                                    }),
                            )
                            .separator()
                            .item(
                                PopupMenuItem::new("New Connection…")
                                    .icon(Icon::empty().path("icons/plus.svg"))
                                    .on_click(|_, window, cx| {
                                        window.dispatch_action(Box::new(NewConnection), cx);
                                    }),
                            )
                    })
                    .child(Icon::empty().path(chevron).xsmall().text_color(muted))
                    .child(
                        Icon::empty()
                            .path("icons/folder.svg")
                            .xsmall()
                            .text_color(muted),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(fg)
                            .child(name),
                    )
                    .child(
                        div()
                            .ml_auto()
                            .text_xs()
                            .font_features(tabular_nums())
                            .text_color(muted)
                            .child(count.to_string()),
                    )
                    .into_any_element()
            }
            ExplorerRow::DataSource {
                scope,
                config,
                depth,
                expanded,
                object_count,
                visible_schemas,
                total_schemas,
                connected,
                introspecting,
            } => {
                let ds_id = config.id;
                let chevron = if expanded {
                    "icons/chevron-down.svg"
                } else {
                    "icons/chevron-right.svg"
                };
                let badge_fg = hex_to_hsla(if is_dark {
                    config.env_tag.dark_fg_hex()
                } else {
                    config.env_tag.light_fg_hex()
                });
                let badge_bg = hex_to_hsla(if is_dark {
                    config.env_tag.dark_bg_hex()
                } else {
                    config.env_tag.light_bg_hex()
                });
                let show_badge = !matches!(config.env_tag, EnvironmentTag::Local);
                let cfg_refresh = (*config).clone();
                let cfg_schemas = (*config).clone();
                let cfg_edit = (*config).clone();
                let cfg_menu = (*config).clone();
                let on_refresh = self.callbacks.on_refresh_ds.clone();
                let on_select_schemas = self.callbacks.on_select_schemas.clone();
                let on_select_schemas_m = on_select_schemas.clone();
                let on_dump_m = self.callbacks.on_dump_sql.clone();
                let on_edit = self.callbacks.on_edit_ds.clone();
                let on_delete = self.callbacks.on_delete_ds.clone();
                let on_disconnect = self.callbacks.on_disconnect_ds.clone();
                let on_new_console = self.callbacks.on_new_console.clone();
                let on_refresh_m = on_refresh.clone();
                let on_edit_m = on_edit.clone();
                let on_delete_m = on_delete.clone();
                let weak_self = cx.weak_entity();

                h_flex()
                    .id(SharedString::from(format!("exp-ds-{ix}")))
                    .h(px(26.0))
                    .w_full()
                    .pl(px(8.0 + (depth as f32) * 14.0))
                    .pr_1p5()
                    .gap_1p5()
                    .items_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_ds(ds_id, cx);
                    }))
                    .context_menu(move |menu, _, _| {
                        let cfg_con = cfg_menu.clone();
                        let cfg_sc = cfg_menu.clone();
                        let cfg_dump = cfg_menu.clone();
                        let cfg_ref = cfg_menu.clone();
                        let cfg_ed = cfg_menu.clone();
                        let cb_con = on_new_console.clone();
                        let cb_sc = on_select_schemas_m.clone();
                        let cb_dump = on_dump_m.clone();
                        let cb_ref = on_refresh_m.clone();
                        let cb_ed = on_edit_m.clone();
                        let cb_disc = on_disconnect.clone();
                        let cb_del = on_delete_m.clone();
                        let w_collapse = weak_self.clone();
                        menu.label(cfg_menu.name.clone())
                            .item(
                                PopupMenuItem::new("New SQL Console")
                                    .icon(Icon::empty().path("icons/square-terminal.svg"))
                                    .on_click(move |_, window, cx| {
                                        if let Some(cb) = &cb_con {
                                            cb(cfg_con.clone(), None, window, cx);
                                        }
                                    }),
                            )
                            .item(
                                PopupMenuItem::new(if total_schemas > 0 {
                                    format!(
                                        "Select Schemas… ({visible_schemas} of {total_schemas})"
                                    )
                                } else {
                                    "Select Schemas…".to_string()
                                })
                                .icon(Icon::empty().path("icons/layout-dashboard.svg"))
                                .on_click(move |_, window, cx| {
                                    if let Some(cb) = &cb_sc {
                                        cb(cfg_sc.clone(), window, cx);
                                    }
                                }),
                            )
                            .item(
                                PopupMenuItem::new("Refresh Selected Schemas")
                                    .icon(Icon::empty().path("icons/refresh-cw.svg"))
                                    .on_click(move |_, window, cx| {
                                        if let Some(cb) = &cb_ref {
                                            cb(cfg_ref.clone(), window, cx);
                                        }
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("Dump Database to .sql…")
                                    .icon(Icon::empty().path("icons/file-text.svg"))
                                    .on_click(move |_, window, cx| {
                                        if let Some(cb) = &cb_dump {
                                            cb(cfg_dump.clone(), None, Vec::new(), window, cx);
                                        }
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("Connection Properties…")
                                    .icon(Icon::empty().path("icons/settings.svg"))
                                    .on_click(move |_, window, cx| {
                                        if let Some(cb) = &cb_ed {
                                            cb(scope, cfg_ed.clone(), window, cx);
                                        }
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("Collapse All")
                                    .icon(Icon::empty().path("icons/chevrons-down-up.svg"))
                                    .on_click(move |_, _, cx| {
                                        let _ =
                                            w_collapse.update(cx, |this, cx| this.collapse_all(cx));
                                    }),
                            )
                            .separator()
                            .item(
                                PopupMenuItem::new("Disconnect")
                                    .icon(Icon::empty().path("icons/close.svg"))
                                    .disabled(!connected)
                                    .on_click(move |_, window, cx| {
                                        if let Some(cb) = &cb_disc {
                                            cb(ds_id, window, cx);
                                        }
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("Remove Data Source")
                                    .icon(Icon::empty().path("icons/delete.svg"))
                                    .danger()
                                    .on_click(move |_, window, cx| {
                                        if let Some(cb) = &cb_del {
                                            cb(ds_id, window, cx);
                                        }
                                    }),
                            )
                    })
                    .child(Icon::empty().path(chevron).xsmall().text_color(muted))
                    .child(
                        div()
                            .w(px(6.0))
                            .h(px(6.0))
                            .rounded_full()
                            .flex_shrink_0()
                            .bg(if connected { success } else { muted }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(fg)
                            .truncate()
                            .child(config.name.clone()),
                    )
                    .when(show_badge, |this| {
                        this.child(
                            div()
                                .px_1()
                                .rounded_sm()
                                .bg(badge_bg)
                                .text_color(badge_fg)
                                .text_size(px(9.5))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(config.env_tag.label().to_string()),
                        )
                    })
                    .child(
                        h_flex()
                            .ml_auto()
                            .items_center()
                            .gap_0p5()
                            .when(introspecting, |this| {
                                this.child(
                                    div()
                                        .px_1()
                                        .rounded_sm()
                                        .bg(theme.muted)
                                        .text_size(px(9.5))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(theme.primary)
                                        .mr_0p5()
                                        .child("Syncing…"),
                                )
                            })
                            .when(total_schemas > 0, |this| {
                                let cb_sc = on_select_schemas.clone();
                                let cfg_sc = cfg_schemas.clone();
                                this.child(
                                    Button::new(SharedString::from(format!("exp-schemas-{ix}")))
                                        .ghost()
                                        .xsmall()
                                        .label(format!("{visible_schemas}/{total_schemas}"))
                                        .tooltip("Select Schemas to display & introspect")
                                        .on_click(move |_, window, cx| {
                                            cx.stop_propagation();
                                            if let Some(cb) = &cb_sc {
                                                cb(cfg_sc.clone(), window, cx);
                                            }
                                        }),
                                )
                            })
                            .when(object_count > 0 && total_schemas == 0, |this| {
                                this.child(
                                    div()
                                        .text_xs()
                                        .font_features(tabular_nums())
                                        .text_color(muted)
                                        .mr_0p5()
                                        .child(object_count.to_string()),
                                )
                            })
                            .child(
                                Button::new(SharedString::from(format!("exp-ref-{ix}")))
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::empty().path("icons/refresh-cw.svg"))
                                    .tooltip("Introspect / Refresh catalog")
                                    .on_click(move |_, window, cx| {
                                        cx.stop_propagation();
                                        if let Some(cb) = &on_refresh {
                                            cb(cfg_refresh.clone(), window, cx);
                                        }
                                    }),
                            )
                            .child(
                                Button::new(SharedString::from(format!("exp-edit-{ix}")))
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::empty().path("icons/settings.svg"))
                                    .tooltip("Edit Data Source settings")
                                    .on_click(move |_, window, cx| {
                                        cx.stop_propagation();
                                        if let Some(cb) = &on_edit {
                                            cb(scope, cfg_edit.clone(), window, cx);
                                        }
                                    }),
                            )
                            .child(
                                Button::new(SharedString::from(format!("exp-del-{ix}")))
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::empty().path("icons/delete.svg"))
                                    .tooltip("Remove Data Source")
                                    .on_click(move |_, window, cx| {
                                        cx.stop_propagation();
                                        if let Some(cb) = &on_delete {
                                            cb(ds_id, window, cx);
                                        }
                                    }),
                            ),
                    )
                    .into_any_element()
            }
            ExplorerRow::EmptySchemasHint {
                config,
                total_schemas,
                depth,
            } => {
                let cfg_pick = (*config).clone();
                let on_pick = self.callbacks.on_select_schemas.clone();
                h_flex()
                    .id(SharedString::from(format!("exp-empty-sc-{ix}")))
                    .h(px(26.0))
                    .w_full()
                    .pl(px(8.0 + (depth as f32) * 14.0))
                    .pr_2()
                    .gap_1p5()
                    .items_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(hover_bg))
                    .on_click(move |_, window, cx| {
                        if let Some(cb) = &on_pick {
                            cb(cfg_pick.clone(), window, cx);
                        }
                    })
                    .child(
                        Icon::empty()
                            .path("icons/layout-dashboard.svg")
                            .xsmall()
                            .text_color(theme.primary),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.primary)
                            .truncate()
                            .child(format!(
                                "0 of {total_schemas} schemas selected — Click to choose…"
                            )),
                    )
                    .into_any_element()
            }
            ExplorerRow::Schema {
                ds_id,
                config,
                schema_name,
                depth,
                expanded,
                hidden,
                level,
                syncing,
            } => {
                let chevron = if expanded {
                    "icons/chevron-down.svg"
                } else {
                    "icons/chevron-right.svg"
                };
                let sc = schema_name.clone();
                let cfg_click = (*config).clone();
                let sc_forget = schema_name.clone();
                let sc_menu = schema_name.clone();
                let cfg_menu = (*config).clone();
                let on_forget = self.callbacks.on_forget_schema.clone();
                let on_forget_m = on_forget.clone();
                let on_new_con = self.callbacks.on_new_console.clone();
                let on_refresh = self.callbacks.on_refresh_ds.clone();
                let on_refresh_schema = self.callbacks.on_expand_schema.clone();
                let on_dump_schema = self.callbacks.on_dump_sql.clone();
                let weak_self = cx.weak_entity();

                h_flex()
                    .id(SharedString::from(format!("exp-schema-{ix}")))
                    .h(px(26.0))
                    .w_full()
                    .pl(px(8.0 + (depth as f32) * 14.0))
                    .pr_1p5()
                    .gap_1p5()
                    .items_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_schema(ds_id, cfg_click.clone(), &sc, level, cx);
                    }))
                    .context_menu(move |menu, _, _| {
                        let cfg_con = cfg_menu.clone();
                        let cfg_ref = cfg_menu.clone();
                        let cfg_ref_sc = cfg_menu.clone();
                        let cfg_dump_sc = cfg_menu.clone();
                        let sc_con = sc_menu.clone();
                        let sc_ref = sc_menu.clone();
                        let sc_dump = sc_menu.clone();
                        let sc_copy = sc_menu.clone();
                        let sc_fg = sc_menu.clone();
                        let cb_con = on_new_con.clone();
                        let cb_ref = on_refresh.clone();
                        let cb_ref_sc = on_refresh_schema.clone();
                        let cb_dump_sc = on_dump_schema.clone();
                        let cb_fg = on_forget_m.clone();
                        let w_collapse = weak_self.clone();
                        menu.label(sc_menu.clone())
                            .item(
                                PopupMenuItem::new("New SQL Console")
                                    .icon(Icon::empty().path("icons/square-terminal.svg"))
                                    .on_click(move |_, window, cx| {
                                        if let Some(cb) = &cb_con {
                                            cb(cfg_con.clone(), Some(sc_con.clone()), window, cx);
                                        }
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("Dump Schema to .sql…")
                                    .icon(Icon::empty().path("icons/file-text.svg"))
                                    .on_click(move |_, window, cx| {
                                        if let Some(cb) = &cb_dump_sc {
                                            cb(
                                                cfg_dump_sc.clone(),
                                                Some(sc_dump.clone()),
                                                Vec::new(),
                                                window,
                                                cx,
                                            );
                                        }
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("Refresh This Schema")
                                    .icon(Icon::empty().path("icons/refresh-cw.svg"))
                                    .on_click(move |_, _, cx| {
                                        if let Some(cb) = &cb_ref_sc {
                                            cb(cfg_ref_sc.clone(), sc_ref.clone(), cx);
                                        }
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("Refresh All Schemas")
                                    .icon(Icon::empty().path("icons/refresh-cw.svg"))
                                    .on_click(move |_, window, cx| {
                                        if let Some(cb) = &cb_ref {
                                            cb(cfg_ref.clone(), window, cx);
                                        }
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("Copy Schema Name")
                                    .icon(Icon::empty().path("icons/copy.svg"))
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            sc_copy.clone(),
                                        ));
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("Collapse All")
                                    .icon(Icon::empty().path("icons/chevrons-down-up.svg"))
                                    .on_click(move |_, _, cx| {
                                        let _ =
                                            w_collapse.update(cx, |this, cx| this.collapse_all(cx));
                                    }),
                            )
                            .separator()
                            .item(
                                PopupMenuItem::new("Forget Cached Schema")
                                    .icon(Icon::empty().path("icons/eye-off.svg"))
                                    .on_click(move |_, window, cx| {
                                        if let Some(cb) = &cb_fg {
                                            cb(ds_id, sc_fg.clone(), window, cx);
                                        }
                                    }),
                            )
                    })
                    .child(Icon::empty().path(chevron).xsmall().text_color(muted))
                    .child(
                        Icon::empty()
                            .path("icons/layout-dashboard.svg")
                            .xsmall()
                            .text_color(muted),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_family(mono)
                            .text_color(if hidden { muted } else { fg })
                            .truncate()
                            .child(schema_name),
                    )
                    .when(syncing, |this| {
                        this.child(
                            div()
                                .px_1()
                                .rounded_sm()
                                .bg(theme.muted)
                                .text_size(px(9.5))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(theme.primary)
                                .child("Loading…"),
                        )
                    })
                    .child(
                        Button::new(SharedString::from(format!("exp-forget-{ix}")))
                            .ghost()
                            .xsmall()
                            .ml_auto()
                            .icon(Icon::empty().path("icons/eye-off.svg"))
                            .tooltip("Forget cached schema")
                            .on_click(move |_, window, cx| {
                                cx.stop_propagation();
                                if let Some(cb) = &on_forget {
                                    cb(ds_id, sc_forget.clone(), window, cx);
                                }
                            }),
                    )
                    .into_any_element()
            }
            ExplorerRow::Object { object, depth } => {
                let icon_path = match object.kind {
                    ObjectKind::View | ObjectKind::MaterializedView => "icons/eye.svg",
                    ObjectKind::Trigger => "icons/info.svg",
                    ObjectKind::Function | ObjectKind::Procedure => "icons/file-text.svg",
                    _ => "icons/gallery-vertical-end.svg",
                };
                let oid = object.id;
                let is_data_obj = matches!(
                    object.kind,
                    ObjectKind::Table | ObjectKind::View | ObjectKind::MaterializedView
                );
                let is_table = matches!(object.kind, ObjectKind::Table);
                let selected = self.selected_object_id == Some(oid);
                let obj_name_copy = object.name.clone();
                let qualified_name = format!("{}.{}", object.schema_name, object.name);
                let on_doc = self.callbacks.on_quick_doc.clone();
                let on_data = self.callbacks.on_jump_to_data.clone();
                let on_select = self.callbacks.on_select_object.clone();
                let on_gen_sel = self.callbacks.on_generate_select.clone();
                let on_mod_tbl = self.callbacks.on_modify_table.clone();
                let on_dump_tbl = self.callbacks.on_dump_sql.clone();
                let parent_ds_cfg = self
                    .data_sources
                    .iter()
                    .find(|(_, d)| d.id == object.data_source_id)
                    .map(|(_, d)| d.clone());
                let obj_schema_for_dump = object.schema_name.clone();
                let obj_name_for_dump = object.name.clone();
                let on_data_dbl = on_data.clone();
                let on_data_m = on_data.clone();
                let on_doc_m = on_doc.clone();

                h_flex()
                    .id(SharedString::from(format!("exp-obj-{ix}")))
                    .h(px(26.0))
                    .w_full()
                    .pl(px(8.0 + (depth as f32) * 14.0))
                    .pr_1p5()
                    .gap_1p5()
                    .items_center()
                    .cursor_pointer()
                    .when(selected, |s| s.bg(hover_bg))
                    .hover(|s| s.bg(hover_bg))
                    .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, window, cx| {
                        this.selected_object_id = Some(oid);
                        if let Some(cb) = &on_select {
                            cb(oid, cx);
                        }
                        if is_data_obj
                            && ev.click_count() >= 2
                            && let Some(cb) = &on_data_dbl
                        {
                            cb(oid, window, cx);
                        }
                        cx.notify();
                    }))
                    .context_menu(move |menu, _, _| {
                        let cb_data = on_data_m.clone();
                        let cb_sel = on_gen_sel.clone();
                        let cb_doc = on_doc_m.clone();
                        let cb_mod = on_mod_tbl.clone();
                        let cb_dump = on_dump_tbl.clone();
                        let ds_dump = parent_ds_cfg.clone();
                        let sc_dump = obj_schema_for_dump.clone();
                        let tbl_dump = obj_name_for_dump.clone();
                        let name_copy = obj_name_copy.clone();
                        let qname_copy = qualified_name.clone();
                        menu.label(qualified_name.clone())
                            .when(is_data_obj, |m| {
                                m.item(
                                    PopupMenuItem::new("View Data (Open Grid)")
                                        .icon(Icon::empty().path("icons/play.svg"))
                                        .on_click(move |_, window, cx| {
                                            if let Some(cb) = &cb_data {
                                                cb(oid, window, cx);
                                            }
                                        }),
                                )
                                .item(
                                    PopupMenuItem::new("Generate SELECT Query")
                                        .icon(Icon::empty().path("icons/square-terminal.svg"))
                                        .on_click(move |_, window, cx| {
                                            if let Some(cb) = &cb_sel {
                                                cb(oid, window, cx);
                                            }
                                        }),
                                )
                            })
                            .item(
                                PopupMenuItem::new("Quick Documentation / DDL (⌃J)")
                                    .icon(Icon::empty().path("icons/info.svg"))
                                    .on_click(move |_, window, cx| {
                                        if let Some(cb) = &cb_doc {
                                            cb(oid, window, cx);
                                        }
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("Copy Name")
                                    .icon(Icon::empty().path("icons/copy.svg"))
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            name_copy.clone(),
                                        ));
                                    }),
                            )
                            .item(
                                PopupMenuItem::new("Copy Qualified Name")
                                    .icon(Icon::empty().path("icons/copy.svg"))
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            qname_copy.clone(),
                                        ));
                                    }),
                            )
                            .when(is_table, |m| {
                                m.separator()
                                    .item(
                                        PopupMenuItem::new("Dump Table to .sql…")
                                            .icon(Icon::empty().path("icons/file-text.svg"))
                                            .disabled(ds_dump.is_none())
                                            .on_click(move |_, window, cx| {
                                                if let (Some(cb), Some(ds)) = (&cb_dump, &ds_dump) {
                                                    cb(
                                                        ds.clone(),
                                                        Some(sc_dump.clone()),
                                                        vec![tbl_dump.clone()],
                                                        window,
                                                        cx,
                                                    );
                                                }
                                            }),
                                    )
                                    .item(
                                        PopupMenuItem::new("Modify Table / DDL…")
                                            .icon(
                                                Icon::empty().path("icons/sliders-horizontal.svg"),
                                            )
                                            .on_click(move |_, window, cx| {
                                                if let Some(cb) = &cb_mod {
                                                    cb(oid, window, cx);
                                                }
                                            }),
                                    )
                            })
                    })
                    .child(Icon::empty().path(icon_path).xsmall().text_color(muted))
                    .child(
                        div()
                            .text_xs()
                            .font_family(mono)
                            .text_color(fg)
                            .truncate()
                            .child(object.name),
                    )
                    .child(
                        h_flex()
                            .ml_auto()
                            .flex_shrink_0()
                            .gap_0p5()
                            .when(is_data_obj, |this| {
                                this.child(
                                    Button::new(SharedString::from(format!("exp-data-{ix}")))
                                        .ghost()
                                        .xsmall()
                                        .icon(Icon::empty().path("icons/play.svg"))
                                        .tooltip("Open Data Grid")
                                        .on_click(move |_, window, cx| {
                                            cx.stop_propagation();
                                            if let Some(cb) = &on_data {
                                                cb(oid, window, cx);
                                            }
                                        }),
                                )
                            })
                            .child(
                                Button::new(SharedString::from(format!("exp-doc-{ix}")))
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::empty().path("icons/info.svg"))
                                    .tooltip("Quick Documentation (⌃J)")
                                    .on_click(move |_, window, cx| {
                                        cx.stop_propagation();
                                        if let Some(cb) = &on_doc {
                                            cb(oid, window, cx);
                                        }
                                    }),
                            ),
                    )
                    .into_any_element()
            }
        }
    }
}

impl EventEmitter<PanelEvent> for ExplorerPanel {}

impl Focusable for ExplorerPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for ExplorerPanel {
    fn panel_name(&self) -> &'static str {
        "explorer"
    }

    fn closable(&self, _cx: &App) -> bool {
        false
    }
}

impl Panel for ExplorerPanel {
    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        SharedString::from("Database")
    }

    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(SharedString::from("Database"))
    }

    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }
}

impl Render for ExplorerPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let is_dark = theme.mode.is_dark();
        let ink = brutal_ink(is_dark);
        let tint = brutal_tint(is_dark);
        let bg = theme.sidebar;
        let muted = theme.muted_foreground;
        let fg = theme.foreground;

        if self.data_sources.is_empty() {
            return v_flex()
                .size_full()
                .bg(bg)
                .child(
                    h_flex()
                        .px_2p5()
                        .py_2()
                        .border_b_2()
                        .border_color(ink)
                        .bg(theme.tab_bar)
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(fg)
                                .child("Connections"),
                        )
                        .child(
                            Button::new("exp-hdr-add")
                                .outline()
                                .xsmall()
                                .border_1()
                                .border_color(ink)
                                .icon(Icon::empty().path("icons/plus.svg"))
                                .label("New")
                                .tooltip(tooltip_with_shortcut(
                                    "New Connection",
                                    SHORTCUT_NEW_CONNECTION,
                                ))
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(NewConnection), cx);
                                }),
                        ),
                )
                .child(
                    v_flex().flex_1().p_3().justify_center().child(
                        v_flex()
                            .p_4()
                            .gap_2p5()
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
                                            .path("icons/hard-drive.svg")
                                            .small()
                                            .text_color(fg),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(fg)
                                            .child("No data sources"),
                                    ),
                            )
                            .child(div().text_xs().text_color(muted).child(
                                "Connect PostgreSQL, MySQL, SQLite, or load the sample database.",
                            ))
                            .child(
                                v_flex()
                                    .gap_2()
                                    .mt_1()
                                    .child(
                                        Button::new("exp-empty-new-conn")
                                            .primary()
                                            .xsmall()
                                            .w_full()
                                            .border_2()
                                            .border_color(ink)
                                            .shadow(brutal_shadow(is_dark, 2.0))
                                            .icon(Icon::empty().path("icons/plus.svg"))
                                            .label("New Connection")
                                            .tooltip(tooltip_with_shortcut(
                                                "New Connection",
                                                SHORTCUT_NEW_CONNECTION,
                                            ))
                                            .on_click(|_, window, cx| {
                                                window.dispatch_action(Box::new(NewConnection), cx);
                                            }),
                                    )
                                    .child(
                                        Button::new("exp-empty-demo-db")
                                            .outline()
                                            .xsmall()
                                            .w_full()
                                            .bg(bg)
                                            .border_1()
                                            .border_color(ink)
                                            .icon(Icon::empty().path("icons/play.svg"))
                                            .label("Load Demo DB")
                                            .tooltip(
                                                "Create and introspect a sample SQLite database",
                                            )
                                            .on_click(|_, window, cx| {
                                                window.dispatch_action(Box::new(TryDemoDb), cx);
                                            }),
                                    ),
                            ),
                    ),
                )
                .into_any_element();
        }

        let row_count = self.rows.len();

        v_flex()
            .size_full()
            .bg(bg)
            .child(
                h_flex()
                    .px_2()
                    .py_1p5()
                    .gap_1p5()
                    .border_b_2()
                    .border_color(ink)
                    .bg(theme.tab_bar)
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.filter_input).xsmall()),
                    )
                    .child(
                        Button::new("exp-tb-collapse")
                            .outline()
                            .xsmall()
                            .border_1()
                            .border_color(ink)
                            .icon(Icon::empty().path("icons/chevrons-down-up.svg"))
                            .tooltip("Collapse All")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.collapse_all(cx);
                            })),
                    )
                    .child(
                        Button::new("exp-tb-add")
                            .primary()
                            .xsmall()
                            .border_1()
                            .border_color(ink)
                            .icon(Icon::empty().path("icons/plus.svg"))
                            .tooltip(tooltip_with_shortcut(
                                "New Connection",
                                SHORTCUT_NEW_CONNECTION,
                            ))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(NewConnection), cx);
                            }),
                    ),
            )
            .child(
                div().flex_1().min_h_0().w_full().child(
                    uniform_list(
                        "rudmes-explorer-tree",
                        row_count,
                        cx.processor(|this, range: std::ops::Range<usize>, window, cx| {
                            range
                                .map(|ix| this.render_row(ix, window, cx))
                                .collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(&self.scroll_handle)
                    .size_full(),
                ),
            )
            .into_any_element()
    }
}
