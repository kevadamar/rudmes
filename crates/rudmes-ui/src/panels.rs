//! Dockable workspace panels: live `ServicesPanel`, live `HistoryPanel` (FTS5 + Audit Log),
//! live `FilesPanel` (attached `.sql` folders), `OutputPanel`, Right Inspector, and `WelcomePanel`.

use crate::actions::{
    ImportDataGrip, NewConnection, NewSqlConsole, OpenCommandPalette, OpenFile, OpenSettings,
    SHORTCUT_COMMAND_PALETTE, SHORTCUT_EXECUTE, SHORTCUT_GOTO_OBJECT, SHORTCUT_NEW_CONNECTION,
    SHORTCUT_NEW_CONSOLE, SHORTCUT_OPEN_FILE, SHORTCUT_SETTINGS, TryDemoDb, tooltip_with_shortcut,
};
use crate::theme::{brutal_ink, brutal_shadow, brutal_tint, tabular_nums};
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement as _, Styled, StyledImage as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::dock::{BasePanel, Panel, PanelEvent};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::kbd::Kbd;
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Icon, Selectable as _, Sizable as _, h_flex, v_flex};
use parking_lot::RwLock;
use rudmes_core::DataSourceId;
use rudmes_storage::{AttachedFolder, Bookmark, HistoryEntry, HistoryStore};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

/// Lightweight session row rendered by [`ServicesPanel`].
#[derive(Debug, Clone)]
pub struct ServiceRow {
    pub ds_id: DataSourceId,
    pub ds_name: String,
    pub state_label: String,
    pub in_transaction: bool,
    pub is_broken: bool,
    pub read_only: bool,
    pub last_error: Option<String>,
}

pub type ServiceActionCb = Rc<dyn Fn(DataSourceId, &mut App)>;

/// Callback bundle for [`ServicesPanel`].
#[derive(Clone, Default)]
pub struct ServicesCallbacks {
    pub on_commit: Option<ServiceActionCb>,
    pub on_rollback: Option<ServiceActionCb>,
    pub on_disconnect: Option<ServiceActionCb>,
    pub on_reset_broken: Option<ServiceActionCb>,
}

impl std::fmt::Debug for ServicesCallbacks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServicesCallbacks").finish_non_exhaustive()
    }
}

/// Live Services panel listing active sessions, tx badges, and recovery controls (`P2-09`).
pub struct ServicesPanel {
    focus_handle: FocusHandle,
    rows: Vec<ServiceRow>,
    callbacks: ServicesCallbacks,
}

impl std::fmt::Debug for ServicesPanel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServicesPanel")
            .field("rows", &self.rows.len())
            .finish_non_exhaustive()
    }
}

impl ServicesPanel {
    #[must_use]
    pub fn new(callbacks: ServicesCallbacks, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            rows: Vec::new(),
            callbacks,
        }
    }

    pub fn set_rows(&mut self, rows: Vec<ServiceRow>, cx: &mut Context<Self>) {
        self.rows = rows;
        cx.notify();
    }
}

impl EventEmitter<PanelEvent> for ServicesPanel {}
impl Focusable for ServicesPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl BasePanel for ServicesPanel {
    fn panel_name(&self) -> &'static str {
        "services"
    }
    fn closable(&self, _cx: &App) -> bool {
        false
    }
}
impl Panel for ServicesPanel {
    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        SharedString::from("Services")
    }
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(SharedString::from("Services"))
    }
    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }
}
impl Render for ServicesPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        if self.rows.is_empty() {
            return div()
                .size_full()
                .bg(theme.sidebar)
                .child(render_empty_section(
                    "icons/network.svg",
                    "0 active connections",
                    "Connections open lazily only when you run a query or refresh a schema.",
                    None,
                    cx,
                ))
                .into_any_element();
        }

        v_flex()
            .size_full()
            .bg(theme.sidebar)
            .p_2()
            .gap_1p5()
            .overflow_hidden()
            .children(self.rows.iter().enumerate().map(|(ix, row)| {
                let ds_id = row.ds_id;
                let dot_color = if row.is_broken {
                    theme.danger
                } else if row.in_transaction {
                    theme.warning
                } else {
                    theme.success
                };
                let on_c = self.callbacks.on_commit.clone();
                let on_r = self.callbacks.on_rollback.clone();
                let on_d = self.callbacks.on_disconnect.clone();
                let on_rst = self.callbacks.on_reset_broken.clone();

                h_flex()
                    .id(SharedString::from(format!("svc-row-{ix}")))
                    .px_2p5()
                    .py_1p5()
                    .rounded_sm()
                    .border_1()
                    .border_color(theme.border)
                    .gap_2()
                    .items_center()
                    .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(dot_color))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(row.ds_name.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "{}{}",
                                row.state_label,
                                if row.read_only { " • RO" } else { "" }
                            )),
                    )
                    .when(row.in_transaction, |this| {
                        this.child(
                            Button::new(SharedString::from(format!("svc-c-{ix}")))
                                .xsmall()
                                .outline()
                                .label("Commit")
                                .on_click(move |_, _, cx| {
                                    if let Some(cb) = &on_c {
                                        cb(ds_id, cx);
                                    }
                                }),
                        )
                        .child(
                            Button::new(SharedString::from(format!("svc-r-{ix}")))
                                .xsmall()
                                .ghost()
                                .label("Rollback")
                                .on_click(move |_, _, cx| {
                                    if let Some(cb) = &on_r {
                                        cb(ds_id, cx);
                                    }
                                }),
                        )
                    })
                    .when(row.is_broken, |this| {
                        this.child(
                            Button::new(SharedString::from(format!("svc-rst-{ix}")))
                                .xsmall()
                                .outline()
                                .label("Acknowledge & Reset")
                                .on_click(move |_, _, cx| {
                                    if let Some(cb) = &on_rst {
                                        cb(ds_id, cx);
                                    }
                                }),
                        )
                    })
                    .child(
                        Button::new(SharedString::from(format!("svc-cls-{ix}")))
                            .ml_auto()
                            .xsmall()
                            .ghost()
                            .icon(Icon::empty().path("icons/close.svg"))
                            .tooltip("Disconnect session")
                            .on_click(move |_, _, cx| {
                                if let Some(cb) = &on_d {
                                    cb(ds_id, cx);
                                }
                            }),
                    )
            }))
            .into_any_element()
    }
}

/// Callback invoked when user clicks a History entry to paste into a SQL console.
pub type PasteSqlCb = Rc<dyn Fn(String, &mut Window, &mut App)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HistoryTabMode {
    History,
    AuditLog,
    Bookmarks,
}

/// Live Query History (`Cmd+Alt+E`), Audit Log (`ShowSQLLog`), & Bookmarks panel (`P2-10`, `P2-11`, `P2-14`).
pub struct HistoryPanel {
    focus_handle: FocusHandle,
    store: Option<HistoryStore>,
    search_input: Entity<InputState>,
    entries: Vec<HistoryEntry>,
    bookmarks: Vec<Bookmark>,
    mode: HistoryTabMode,
    on_paste_sql: Option<PasteSqlCb>,
    _sub: Subscription,
}

impl std::fmt::Debug for HistoryPanel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HistoryPanel")
            .field("entries", &self.entries.len())
            .field("bookmarks", &self.bookmarks.len())
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

impl HistoryPanel {
    pub fn new(
        store: Option<HistoryStore>,
        on_paste_sql: Option<PasteSqlCb>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search history (FTS5)…"));
        let sub = cx.subscribe(&search_input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.reload(cx);
            }
        });
        let mut panel = Self {
            focus_handle: cx.focus_handle(),
            store,
            search_input,
            entries: Vec::new(),
            bookmarks: Vec::new(),
            mode: HistoryTabMode::History,
            on_paste_sql,
            _sub: sub,
        };
        panel.reload(cx);
        panel
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let q = self.search_input.read(cx).value().to_string();
        match &self.store {
            Some(store) => match self.mode {
                HistoryTabMode::History => {
                    self.entries = store.search_history(&q, None, 60).unwrap_or_default();
                }
                HistoryTabMode::AuditLog => {
                    self.entries = store
                        .list_audit_log(60)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|a| HistoryEntry {
                            id: a.id,
                            data_source_id: a.data_source_id,
                            data_source_name: a.data_source_name,
                            sql_text: a.sql_text,
                            status: a.status,
                            duration_ms: a.duration_ms,
                            row_count: None,
                            error_message: None,
                            executed_at: a.executed_at,
                        })
                        .collect();
                }
                HistoryTabMode::Bookmarks => {
                    self.bookmarks = store.list_bookmarks().unwrap_or_default();
                }
            },
            None => {
                self.entries.clear();
                self.bookmarks.clear();
            }
        }
        cx.notify();
    }
}

impl EventEmitter<PanelEvent> for HistoryPanel {}
impl Focusable for HistoryPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl BasePanel for HistoryPanel {
    fn panel_name(&self) -> &'static str {
        "history"
    }
    fn closable(&self, _cx: &App) -> bool {
        false
    }
}
impl Panel for HistoryPanel {
    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        SharedString::from("History")
    }
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(SharedString::from("History"))
    }
    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }
}
impl Render for HistoryPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();

        v_flex()
            .size_full()
            .bg(theme.sidebar)
            .child(
                h_flex()
                    .px_2()
                    .py_1()
                    .gap_1p5()
                    .border_b_1()
                    .border_color(theme.border)
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .child(Input::new(&self.search_input).xsmall()),
                    )
                    .child(
                        Button::new("hist-mode-btn")
                            .xsmall()
                            .ghost()
                            .selected(self.mode == HistoryTabMode::History)
                            .label("History")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.mode = HistoryTabMode::History;
                                this.reload(cx);
                            })),
                    )
                    .child(
                        Button::new("hist-audit-btn")
                            .xsmall()
                            .ghost()
                            .selected(self.mode == HistoryTabMode::AuditLog)
                            .label("Audit Log")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.mode = HistoryTabMode::AuditLog;
                                this.reload(cx);
                            })),
                    )
                    .child(
                        Button::new("hist-bm-btn")
                            .xsmall()
                            .ghost()
                            .selected(self.mode == HistoryTabMode::Bookmarks)
                            .label("Bookmarks")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.mode = HistoryTabMode::Bookmarks;
                                this.reload(cx);
                            })),
                    ),
            )
            .child(if self.mode == HistoryTabMode::Bookmarks {
                if self.bookmarks.is_empty() {
                    div()
                        .flex_1()
                        .child(render_empty_section(
                            "icons/star.svg",
                            "No bookmarks yet",
                            "Press ⌘F3 inside a SQL console to bookmark a line.",
                            None,
                            cx,
                        ))
                        .into_any_element()
                } else {
                    v_flex()
                        .flex_1()
                        .min_h_0()
                        .overflow_hidden()
                        .p_1p5()
                        .gap_1()
                        .children(self.bookmarks.iter().enumerate().map(|(ix, bm)| {
                            let bm_id = bm.id;
                            let line_txt =
                                bm.line_number.map(|l| format!(":{l}")).unwrap_or_default();
                            h_flex()
                                .id(SharedString::from(format!("bm-row-{ix}")))
                                .px_2()
                                .py_1()
                                .rounded_sm()
                                .gap_2()
                                .items_center()
                                .hover(|s| s.bg(theme.muted))
                                .child(
                                    Icon::empty()
                                        .path("icons/star-fill.svg")
                                        .xsmall()
                                        .text_color(theme.warning),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .text_xs()
                                        .font_family(mono.clone())
                                        .text_color(theme.foreground)
                                        .truncate()
                                        .child(format!("{} ({}{line_txt})", bm.label, bm.target)),
                                )
                                .child(
                                    Button::new(SharedString::from(format!("bm-del-{ix}")))
                                        .xsmall()
                                        .ghost()
                                        .icon(Icon::empty().path("icons/close.svg"))
                                        .tooltip("Delete bookmark")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(st) = &this.store {
                                                let _ = st.delete_bookmark(bm_id);
                                            }
                                            this.reload(cx);
                                        })),
                                )
                        }))
                        .into_any_element()
                }
            } else if self.entries.is_empty() {
                div()
                    .flex_1()
                    .child(render_empty_section(
                        "icons/book-open.svg",
                        "No entries found",
                        "Executed queries are indexed locally with SQLite FTS5.",
                        None,
                        cx,
                    ))
                    .into_any_element()
            } else {
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .p_1p5()
                    .gap_1()
                    .children(self.entries.iter().take(20).enumerate().map(|(ix, e)| {
                        let sql = e.sql_text.clone();
                        let paste = self.on_paste_sql.clone();
                        let ok = e.status == "ok";
                        h_flex()
                            .id(SharedString::from(format!("hist-row-{ix}")))
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .gap_2()
                            .items_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.muted))
                            .on_click(move |_, window, cx| {
                                if let Some(cb) = &paste {
                                    cb(sql.clone(), window, cx);
                                }
                            })
                            .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(if ok {
                                theme.success
                            } else {
                                theme.danger
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .font_family(mono.clone())
                                    .text_color(theme.foreground)
                                    .truncate()
                                    .child(e.sql_text.replace('\n', " ")),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_features(tabular_nums())
                                    .text_color(theme.muted_foreground)
                                    .child(format!(
                                        "{} • {:.1} ms",
                                        e.data_source_name, e.duration_ms
                                    )),
                            )
                    }))
                    .into_any_element()
            })
    }
}

/// Callback opening a local `.sql` file in a new SQL Console tab.
pub type OpenSqlFileCb = Rc<dyn Fn(String, &mut Window, &mut App)>;

/// Attached SQL folders browser panel (`AttachDirectory` / `DetachDirectory`, `P2-13`).
pub struct FilesPanel {
    focus_handle: FocusHandle,
    store: Option<HistoryStore>,
    path_input: Entity<InputState>,
    folders: Vec<AttachedFolder>,
    on_open_file: Option<OpenSqlFileCb>,
}

impl std::fmt::Debug for FilesPanel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FilesPanel")
            .field("folders", &self.folders.len())
            .finish_non_exhaustive()
    }
}

impl FilesPanel {
    pub fn new(
        store: Option<HistoryStore>,
        on_open_file: Option<OpenSqlFileCb>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let path_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("/path/to/sql-scripts"));
        let folders = store
            .as_ref()
            .and_then(|s| s.list_attached_folders().ok())
            .unwrap_or_default();
        Self {
            focus_handle: cx.focus_handle(),
            store,
            path_input,
            folders,
            on_open_file,
        }
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.folders = self
            .store
            .as_ref()
            .and_then(|s| s.list_attached_folders().ok())
            .unwrap_or_default();
        cx.notify();
    }

    fn attach_from_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.path_input.read(cx).value().trim().to_string();
        if raw.is_empty() {
            return;
        }
        let label = Path::new(&raw)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("scripts")
            .to_string();
        if let Some(store) = &self.store {
            let _ = store.attach_folder(&raw, &label);
        }
        self.path_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.reload(cx);
    }
}

impl EventEmitter<PanelEvent> for FilesPanel {}
impl Focusable for FilesPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl BasePanel for FilesPanel {
    fn panel_name(&self) -> &'static str {
        "files"
    }
    fn closable(&self, _cx: &App) -> bool {
        false
    }
}
impl Panel for FilesPanel {
    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        SharedString::from("Files")
    }
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(SharedString::from("Files"))
    }
    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }
}
impl Render for FilesPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();

        v_flex()
            .size_full()
            .bg(theme.sidebar)
            .child(
                h_flex()
                    .px_2()
                    .py_1p5()
                    .gap_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(div().flex_1().child(Input::new(&self.path_input).xsmall()))
                    .child(
                        Button::new("files-attach")
                            .ghost()
                            .xsmall()
                            .icon(Icon::empty().path("icons/plus.svg"))
                            .tooltip("Attach SQL folder")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.attach_from_input(window, cx);
                            })),
                    ),
            )
            .child(if self.folders.is_empty() {
                div()
                    .flex_1()
                    .child(render_empty_section(
                        "icons/folder.svg",
                        "No folder attached",
                        "Paste a local directory path above to browse .sql scripts.",
                        None,
                        cx,
                    ))
                    .into_any_element()
            } else {
                v_flex()
                    .flex_1()
                    .p_2()
                    .gap_2()
                    .overflow_hidden()
                    .children(self.folders.iter().enumerate().map(|(fix, folder)| {
                        let fpath = folder.path.clone();
                        let sql_files: Vec<(String, String)> = std::fs::read_dir(&folder.path)
                            .into_iter()
                            .flatten()
                            .filter_map(|e| e.ok())
                            .filter_map(|e| {
                                let p = e.path();
                                let ext = p.extension()?.to_str()?;
                                if matches!(ext, "sql" | "ddl" | "prc" | "fnc") {
                                    let name = p.file_name()?.to_str()?.to_string();
                                    Some((name, p.to_string_lossy().into_owned()))
                                } else {
                                    None
                                }
                            })
                            .take(40)
                            .collect();

                        v_flex()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .child(
                                        Icon::empty()
                                            .path("icons/folder-open.svg")
                                            .xsmall()
                                            .text_color(theme.muted_foreground),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(theme.foreground)
                                            .child(folder.label.clone()),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!("f-detach-{fix}")))
                                            .ml_auto()
                                            .ghost()
                                            .xsmall()
                                            .icon(Icon::empty().path("icons/close.svg"))
                                            .tooltip("Detach folder")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let Some(st) = &this.store {
                                                    let _ = st.detach_folder(&fpath);
                                                }
                                                this.reload(cx);
                                            })),
                                    ),
                            )
                            .children(sql_files.into_iter().enumerate().map(
                                |(si, (name, full))| {
                                    let open_cb = self.on_open_file.clone();
                                    h_flex()
                                        .id(SharedString::from(format!("sqlf-{fix}-{si}")))
                                        .pl_4()
                                        .py_0p5()
                                        .gap_1p5()
                                        .rounded_sm()
                                        .items_center()
                                        .cursor_pointer()
                                        .hover(|s| s.bg(theme.muted))
                                        .on_click(move |_, window, cx| {
                                            if let Some(cb) = &open_cb {
                                                cb(full.clone(), window, cx);
                                            }
                                        })
                                        .child(
                                            Icon::empty()
                                                .path("icons/file-text.svg")
                                                .xsmall()
                                                .text_color(theme.muted_foreground),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_family(mono.clone())
                                                .text_color(theme.foreground)
                                                .child(name),
                                        )
                                },
                            ))
                    }))
                    .into_any_element()
            })
    }
}

/// Lightweight log line displayed in the Output panel.
#[derive(Debug, Clone)]
pub struct OutputEntry {
    pub level: OutputLevel,
    pub timestamp: String,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputLevel {
    Info,
    Warn,
    Error,
}

pub type SharedOutputLog = Arc<RwLock<Vec<OutputEntry>>>;

fn render_empty_section(
    icon_path: &'static str,
    title: &'static str,
    body: &'static str,
    hint: Option<&'static str>,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    let is_dark = theme.mode.is_dark();
    let ink = brutal_ink(is_dark);
    let tint = brutal_tint(is_dark);
    v_flex()
        .size_full()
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
                                .path(icon_path)
                                .small()
                                .text_color(theme.foreground),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(theme.foreground)
                                .child(title),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(body),
                )
                .when_some(hint, |this, h| {
                    this.child(
                        div()
                            .mt_1()
                            .px_2()
                            .py_0p5()
                            .rounded(px(3.0))
                            .border_1()
                            .border_color(ink)
                            .bg(theme.sidebar)
                            .text_xs()
                            .font_family(theme.mono_font_family.clone())
                            .text_color(theme.foreground)
                            .child(h),
                    )
                }),
        )
}

/// UI-local tree representation of an execution plan node (`P4-14`).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ExplainViewNode {
    pub operator: String,
    pub relation: Option<String>,
    pub estimated_cost: Option<f64>,
    pub estimated_rows: Option<f64>,
    pub actual_time_ms: Option<f64>,
    pub actual_rows: Option<f64>,
    pub detail: String,
    pub children: Vec<ExplainViewNode>,
}

/// Interactive Explain Plan Visualizer (`P4-14`) with cost bars,
/// bottleneck highlight (> 30% total cost), Raw JSON toggle, and Copy Plan.
pub struct ExplainPanel {
    focus_handle: FocusHandle,
    plan: Option<ExplainViewNode>,
    raw_mode: bool,
}

impl std::fmt::Debug for ExplainPanel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExplainPanel")
            .field("has_plan", &self.plan.is_some())
            .field("raw_mode", &self.raw_mode)
            .finish_non_exhaustive()
    }
}

impl ExplainPanel {
    #[must_use]
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            plan: None,
            raw_mode: false,
        }
    }

    pub fn set_plan(&mut self, plan: ExplainViewNode, cx: &mut Context<Self>) {
        self.plan = Some(plan);
        cx.notify();
    }
}

impl EventEmitter<PanelEvent> for ExplainPanel {}
impl Focusable for ExplainPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl BasePanel for ExplainPanel {
    fn panel_name(&self) -> &'static str {
        "explain"
    }
    fn closable(&self, _cx: &App) -> bool {
        false
    }
}
impl Panel for ExplainPanel {
    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        SharedString::from("Explain")
    }
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(SharedString::from("Explain"))
    }
    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }
}
impl Render for ExplainPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();
        let Some(root) = self.plan.clone() else {
            return div()
                .size_full()
                .bg(theme.sidebar)
                .child(render_empty_section(
                    "icons/chart-pie.svg",
                    "No execution plan loaded",
                    "Click Explain or Analyze in the SQL console to inspect operator costs.",
                    None,
                    cx,
                ))
                .into_any_element();
        };
        let raw_json = serde_json::to_string_pretty(&root).unwrap_or_default();
        let raw_copy = raw_json.clone();
        let total_cost = root
            .estimated_cost
            .unwrap_or(0.0)
            .max(max_plan_cost(&root))
            .max(1.0);
        let mut flat = Vec::new();
        flatten_explain(&root, 0, &mut flat);

        v_flex()
            .size_full()
            .bg(theme.sidebar)
            .child(
                h_flex()
                    .px_2()
                    .py_1()
                    .gap_1p5()
                    .border_b_1()
                    .border_color(theme.border)
                    .items_center()
                    .child(
                        Button::new("exp-tree-btn")
                            .xsmall()
                            .ghost()
                            .selected(!self.raw_mode)
                            .label("Tree / Cost")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.raw_mode = false;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("exp-raw-btn")
                            .xsmall()
                            .ghost()
                            .selected(self.raw_mode)
                            .label("Raw JSON")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.raw_mode = true;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("exp-copy-btn")
                            .ml_auto()
                            .xsmall()
                            .ghost()
                            .label("Copy Plan")
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    raw_copy.clone(),
                                ));
                            }),
                    ),
            )
            .child(if self.raw_mode {
                div()
                    .flex_1()
                    .p_2p5()
                    .font_family(mono)
                    .text_xs()
                    .overflow_hidden()
                    .text_color(theme.foreground)
                    .child(raw_json)
                    .into_any_element()
            } else {
                v_flex()
                    .flex_1()
                    .p_2()
                    .gap_1()
                    .font_family(mono)
                    .font_features(tabular_nums())
                    .text_xs()
                    .overflow_hidden()
                    .children(flat.into_iter().take(40).map(|(depth, node)| {
                        let cost = node.estimated_cost.unwrap_or(0.0);
                        let ratio = (cost / total_cost).clamp(0.0, 1.0);
                        let bottleneck = ratio > 0.30;
                        let bar_color = if bottleneck {
                            theme.danger
                        } else {
                            theme.accent
                        };
                        h_flex()
                            .pl(px(depth as f32 * 16.0))
                            .py_0p5()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .w(px((ratio * 90.0) as f32).max(px(4.0)))
                                    .h(px(7.0))
                                    .rounded_sm()
                                    .bg(bar_color),
                            )
                            .child(
                                div()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(if bottleneck {
                                        theme.danger
                                    } else {
                                        theme.foreground
                                    })
                                    .child(format!(
                                        "{}{}",
                                        node.operator,
                                        node.relation
                                            .as_deref()
                                            .map(|r| format!(" on {r}"))
                                            .unwrap_or_default()
                                    )),
                            )
                            .when_some(node.estimated_cost, |d, c| {
                                d.child(
                                    div()
                                        .text_color(theme.muted_foreground)
                                        .child(format!("cost={c:.1}")),
                                )
                            })
                            .when_some(node.actual_time_ms, |d, ms| {
                                d.child(div().text_color(theme.warning).child(format!("{ms:.2}ms")))
                            })
                            .when(bottleneck, |d| {
                                d.child(
                                    div()
                                        .px_1()
                                        .rounded_sm()
                                        .bg(theme.danger)
                                        .text_color(theme.background)
                                        .text_size(px(9.5))
                                        .child("BOTTLENECK >30%"),
                                )
                            })
                            .child(
                                div()
                                    .text_color(theme.muted_foreground)
                                    .truncate()
                                    .child(node.detail),
                            )
                    }))
                    .into_any_element()
            })
            .into_any_element()
    }
}

fn max_plan_cost(node: &ExplainViewNode) -> f64 {
    let mut best = node.estimated_cost.unwrap_or(0.0);
    for ch in &node.children {
        best = best.max(max_plan_cost(ch));
    }
    best
}

fn flatten_explain(node: &ExplainViewNode, depth: usize, out: &mut Vec<(usize, ExplainViewNode)>) {
    out.push((depth, node.clone()));
    for ch in &node.children {
        flatten_explain(ch, depth + 1, out);
    }
}

pub type JumpProblemCb = Rc<dyn Fn(u32, u32, &mut Window, &mut App)>;

/// Live SQL Inspections panel with severity filter & 1-click jump (`P4-08`).
pub struct ProblemsPanel {
    focus_handle: FocusHandle,
    items: Vec<rudmes_sql::SqlDiagnostic>,
    filter: Option<rudmes_sql::InspectionSeverity>,
    on_jump: Option<JumpProblemCb>,
}

impl std::fmt::Debug for ProblemsPanel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProblemsPanel")
            .field("items", &self.items.len())
            .finish_non_exhaustive()
    }
}

impl ProblemsPanel {
    #[must_use]
    pub fn new(on_jump: Option<JumpProblemCb>, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            items: Vec::new(),
            filter: None,
            on_jump,
        }
    }

    pub fn set_diagnostics(
        &mut self,
        items: Vec<rudmes_sql::SqlDiagnostic>,
        cx: &mut Context<Self>,
    ) {
        self.items = items;
        cx.notify();
    }
}

impl EventEmitter<PanelEvent> for ProblemsPanel {}
impl Focusable for ProblemsPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl BasePanel for ProblemsPanel {
    fn panel_name(&self) -> &'static str {
        "problems"
    }
    fn closable(&self, _cx: &App) -> bool {
        false
    }
}
impl Panel for ProblemsPanel {
    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        SharedString::from("Problems")
    }
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(SharedString::from("Problems"))
    }
    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }
}
impl Render for ProblemsPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();
        let visible: Vec<_> = self
            .items
            .iter()
            .filter(|d| self.filter.is_none_or(|f| d.severity == f))
            .cloned()
            .collect();

        v_flex()
            .size_full()
            .bg(theme.sidebar)
            .child(
                h_flex()
                    .px_2()
                    .py_1()
                    .gap_1()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        Button::new("prob-all")
                            .xsmall()
                            .ghost()
                            .selected(self.filter.is_none())
                            .label(format!("All ({})", self.items.len()))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.filter = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("prob-err")
                            .xsmall()
                            .ghost()
                            .selected(self.filter == Some(rudmes_sql::InspectionSeverity::Error))
                            .label("Errors")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.filter = Some(rudmes_sql::InspectionSeverity::Error);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("prob-warn")
                            .xsmall()
                            .ghost()
                            .selected(self.filter == Some(rudmes_sql::InspectionSeverity::Warning))
                            .label("Warnings")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.filter = Some(rudmes_sql::InspectionSeverity::Warning);
                                cx.notify();
                            })),
                    ),
            )
            .child(if visible.is_empty() {
                div()
                    .flex_1()
                    .child(render_empty_section(
                        "icons/triangle-alert.svg",
                        "No SQL problems",
                        "Safety and semantic checks (e.g. DELETE without WHERE) appear live as you type.",
                        None,
                        cx,
                    ))
                    .into_any_element()
            } else {
                v_flex()
                    .flex_1()
                    .p_1p5()
                    .gap_1()
                    .overflow_hidden()
                    .children(visible.into_iter().take(25).enumerate().map(|(ix, d)| {
                        let color = match d.severity {
                            rudmes_sql::InspectionSeverity::Error => theme.danger,
                            rudmes_sql::InspectionSeverity::Warning => theme.warning,
                            rudmes_sql::InspectionSeverity::Hint => theme.muted_foreground,
                        };
                        let jump = self.on_jump.clone();
                        let line = d.line;
                        let col = d.column;
                        h_flex()
                            .id(SharedString::from(format!("prob-r-{ix}")))
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .gap_2()
                            .items_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.muted))
                            .on_click(move |_, w, cx| {
                                if let Some(cb) = &jump {
                                    cb(line, col, w, cx);
                                }
                            })
                            .child(
                                div()
                                    .font_family(mono.clone())
                                    .text_xs()
                                    .text_color(color)
                                    .child(d.code),
                            )
                            .child(div().flex_1().text_xs().text_color(theme.foreground).truncate().child(d.message))
                            .child(
                                div()
                                    .font_family(mono.clone())
                                    .font_features(tabular_nums())
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!("L{line}")),
                            )
                    }))
                    .into_any_element()
            })
            .into_any_element()
    }
}

/// Live SQL Structure View (`Cmd+7`, `P4-15`) listing statements, CTEs & DDL objects.
pub struct StructurePanel {
    focus_handle: FocusHandle,
    items: Vec<rudmes_sql::OutlineItem>,
    on_jump: Option<JumpProblemCb>,
}

impl std::fmt::Debug for StructurePanel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StructurePanel")
            .field("items", &self.items.len())
            .finish_non_exhaustive()
    }
}

impl StructurePanel {
    #[must_use]
    pub fn new(on_jump: Option<JumpProblemCb>, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            items: Vec::new(),
            on_jump,
        }
    }

    pub fn set_outline(&mut self, items: Vec<rudmes_sql::OutlineItem>, cx: &mut Context<Self>) {
        self.items = items;
        cx.notify();
    }
}

impl EventEmitter<PanelEvent> for StructurePanel {}
impl Focusable for StructurePanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl BasePanel for StructurePanel {
    fn panel_name(&self) -> &'static str {
        "structure"
    }
    fn closable(&self, _cx: &App) -> bool {
        false
    }
}
impl Panel for StructurePanel {
    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        SharedString::from("Structure")
    }
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(SharedString::from("Structure"))
    }
    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }
}
impl Render for StructurePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();
        if self.items.is_empty() {
            return div()
                .size_full()
                .bg(theme.sidebar)
                .child(render_empty_section(
                    "icons/inspector.svg",
                    "No active script",
                    "Outline of statements, CTEs, views, and routines appears as you edit.",
                    None,
                    cx,
                ))
                .into_any_element();
        }
        v_flex()
            .size_full()
            .bg(theme.sidebar)
            .p_2()
            .gap_1()
            .overflow_hidden()
            .children(self.items.iter().enumerate().map(|(ix, item)| {
                let line = item.line;
                let jump = self.on_jump.clone();
                h_flex()
                    .id(SharedString::from(format!("str-r-{ix}")))
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .gap_2()
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.muted))
                    .on_click(move |_, w, cx| {
                        if let Some(cb) = &jump {
                            cb(line, 1, w, cx);
                        }
                    })
                    .child(div().text_xs().text_color(theme.primary).child(item.kind))
                    .child(
                        div()
                            .flex_1()
                            .font_family(mono.clone())
                            .text_xs()
                            .text_color(theme.foreground)
                            .truncate()
                            .child(item.name.clone()),
                    )
                    .child(
                        div()
                            .font_family(mono.clone())
                            .font_features(tabular_nums())
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("L{line}")),
                    )
            }))
            .into_any_element()
    }
}

pub type ValueApplyEditCb = Rc<dyn Fn(usize, usize, String, &mut App)>;

pub type LobActionCb = Rc<dyn Fn(usize, usize, &mut Window, &mut App)>;

/// Right-dock Maximized Value Editor & Binary/Hex/Image Inspector (`P3-15`, `P3-16`, `P3-21`).
pub struct ValueEditorPanel {
    focus_handle: FocusHandle,
    cell: Option<crate::data_grid::SelectedCellInfo>,
    editor: Entity<InputState>,
    soft_wrap: bool,
    on_apply_edit: Option<ValueApplyEditCb>,
    on_load_full_cell: Option<LobActionCb>,
}

impl std::fmt::Debug for ValueEditorPanel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ValueEditorPanel")
            .field("has_cell", &self.cell.is_some())
            .finish_non_exhaustive()
    }
}

impl ValueEditorPanel {
    pub fn new(
        on_apply_edit: Option<ValueApplyEditCb>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| InputState::new(window, cx).placeholder("Cell value…"));
        Self {
            focus_handle: cx.focus_handle(),
            cell: None,
            editor,
            soft_wrap: true,
            on_apply_edit,
            on_load_full_cell: None,
        }
    }

    /// Attaches an optional callback invoked by `Load Full Cell` for truncated >4 KiB LOBs (`P3-16`).
    pub fn set_load_full_cell_cb(&mut self, cb: LobActionCb) {
        self.on_load_full_cell = Some(cb);
    }

    pub fn set_cell(
        &mut self,
        cell: crate::data_grid::SelectedCellInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let formatted = rudmes_grid::pretty_format_value(&cell.display_value);
        self.editor
            .update(cx, |s, cx| s.set_value(formatted, window, cx));
        self.cell = Some(cell);
        cx.notify();
    }
}

impl EventEmitter<PanelEvent> for ValueEditorPanel {}
impl Focusable for ValueEditorPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl BasePanel for ValueEditorPanel {
    fn panel_name(&self) -> &'static str {
        "value_editor"
    }
    fn closable(&self, _cx: &App) -> bool {
        false
    }
}
impl Panel for ValueEditorPanel {
    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        SharedString::from("Value")
    }
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(SharedString::from("Value"))
    }
    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }
}
impl Render for ValueEditorPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();
        let Some(cell) = self.cell.clone() else {
            return div()
                .size_full()
                .bg(theme.sidebar)
                .child(render_empty_section(
                    "icons/file-text.svg",
                    "Select a cell",
                    "Inspect formatted JSON/XML/SQL, binary hex dumps, or edit values here.",
                    None,
                    cx,
                ))
                .into_any_element();
        };

        let raw = cell
            .raw_bytes
            .clone()
            .unwrap_or_else(|| cell.display_value.as_bytes().to_vec());
        let kind = rudmes_grid::detect_lob_kind(&raw);
        let is_url =
            cell.display_value.starts_with("http://") || cell.display_value.starts_with("https://");
        let is_local_path = !cell.display_value.is_empty()
            && !cell.display_value.contains('\n')
            && Path::new(&cell.display_value).exists();
        let open_target = (is_url || is_local_path).then(|| cell.display_value.clone());
        let img_dims = parse_image_dimensions(&raw);
        let img_preview_path = if kind.is_image() {
            write_private_lob_preview(&raw, kind)
        } else {
            None
        };
        let raw_for_save = raw.clone();
        let save_col_name = cell.column_name.clone();
        let apply_cb = self.on_apply_edit.clone();
        let apply_cb_upload = self.on_apply_edit.clone();
        let load_full_cb = self.on_load_full_cell.clone();
        let is_truncated = cell.is_truncated;
        let r = cell.row;
        let c = cell.col;

        v_flex()
            .size_full()
            .bg(theme.sidebar)
            .p_2()
            .gap_2()
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .truncate()
                            .child(format!("{} (R{})", cell.column_name, r + 1)),
                    )
                    .child(
                        div()
                            .ml_auto()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .bg(theme.muted)
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(kind.label()),
                    ),
            )
            .when(cell.is_truncated, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(theme.warning)
                        .child("Preview truncated at 4 KiB (use Load Full Cell via query)."),
                )
            })
            .when_some(img_preview_path, |this, path| {
                this.child(
                    div().w_full().p_1().rounded_sm().bg(theme.muted).child(
                        gpui::img(path)
                            .w_full()
                            .max_h(px(180.0))
                            .object_fit(gpui::ObjectFit::Contain),
                    ),
                )
            })
            .when_some(img_dims, |this, (w, h)| {
                this.child(
                    div()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .bg(theme.muted)
                        .font_features(tabular_nums())
                        .text_xs()
                        .text_color(theme.foreground)
                        .child(format!(
                            "Image Preview Metadata: {} · {w}×{h} px · {} bytes",
                            kind.label(),
                            raw.len()
                        )),
                )
            })
            .child(
                if kind == rudmes_grid::LobKind::Binary || img_dims.is_some() {
                    div()
                        .flex_1()
                        .p_2()
                        .rounded_sm()
                        .bg(theme.muted)
                        .font_family(mono.clone())
                        .font_features(tabular_nums())
                        .text_xs()
                        .overflow_hidden()
                        .child(rudmes_grid::format_hex_dump(&raw, 1024))
                        .into_any_element()
                } else {
                    v_flex()
                        .flex_1()
                        .gap_1p5()
                        .child(Input::new(&self.editor).xsmall())
                        .child(
                            div()
                                .flex_1()
                                .p_2()
                                .rounded_sm()
                                .bg(theme.muted)
                                .font_family(mono.clone())
                                .text_xs()
                                .overflow_hidden()
                                .when(!self.soft_wrap, |d| d.truncate())
                                .child(rudmes_grid::pretty_format_value(&cell.display_value)),
                        )
                        .into_any_element()
                },
            )
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .child(
                        Button::new("ve-apply")
                            .primary()
                            .xsmall()
                            .label("Apply to Grid")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let v = this.editor.read(cx).value().to_string();
                                if let Some(cb) = &apply_cb {
                                    cb(r, c, v, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new("ve-wrap")
                            .ghost()
                            .xsmall()
                            .label(if self.soft_wrap {
                                "Wrap: ON"
                            } else {
                                "Wrap: OFF"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.soft_wrap = !this.soft_wrap;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("ve-save")
                            .ghost()
                            .xsmall()
                            .label("Copy")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let v = this.editor.read(cx).value().to_string();
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(v));
                            })),
                    )
                    .when(is_truncated, |this| {
                        let cb_full = load_full_cb.clone();
                        this.child(
                            Button::new("ve-load-full")
                                .outline()
                                .xsmall()
                                .label("Load Full")
                                .tooltip("Fetch full untruncated LOB value")
                                .on_click(move |_, window, cx| {
                                    if let Some(cb) = &cb_full {
                                        cb(r, c, window, cx);
                                    }
                                }),
                        )
                    })
                    .child(
                        Button::new("ve-load-file")
                            .outline()
                            .xsmall()
                            .label("Load File")
                            .tooltip("Load a local file into this cell/BLOB")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                                    files: true,
                                    directories: false,
                                    multiple: false,
                                    prompt: Some(SharedString::from("Load file into cell")),
                                });
                                let apply_opt = apply_cb_upload.clone();
                                let weak = cx.weak_entity();
                                window
                                    .spawn(cx, async move |cx| {
                                        if let Ok(Ok(Some(paths))) = rx.await
                                            && let Some(path) = paths.first()
                                            && let Ok(bytes) = std::fs::read(path)
                                        {
                                            let payload = match String::from_utf8(bytes.clone()) {
                                                Ok(text) => text,
                                                Err(_) => {
                                                    let mut hex =
                                                        String::with_capacity(bytes.len() * 2 + 2);
                                                    hex.push_str("0x");
                                                    for b in &bytes {
                                                        hex.push_str(&format!("{b:02x}"));
                                                    }
                                                    hex
                                                }
                                            };
                                            let _ = weak.update(cx, |panel, cx| {
                                                if let Some(cell) = &mut panel.cell {
                                                    cell.raw_bytes = Some(bytes);
                                                    cell.display_value = payload.clone();
                                                    cell.is_truncated = false;
                                                }
                                                if let Some(cb) = &apply_opt {
                                                    cb(r, c, payload, cx);
                                                }
                                                cx.notify();
                                            });
                                        }
                                    })
                                    .detach();
                                let _ = this;
                            })),
                    )
                    .child(
                        Button::new("ve-save-lob")
                            .outline()
                            .xsmall()
                            .label("Save LOB")
                            .tooltip("Save binary/LOB bytes to Downloads")
                            .on_click(move |_, _, _| {
                                let dir = std::env::var_os("HOME")
                                    .map(|h| std::path::PathBuf::from(h).join("Downloads"))
                                    .unwrap_or_else(std::env::temp_dir);
                                let safe_col: String = save_col_name
                                    .chars()
                                    .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
                                    .collect();
                                let ext = match kind {
                                    rudmes_grid::LobKind::Png => "png",
                                    rudmes_grid::LobKind::Jpeg => "jpg",
                                    rudmes_grid::LobKind::Gif => "gif",
                                    rudmes_grid::LobKind::WebP => "webp",
                                    rudmes_grid::LobKind::Svg => "svg",
                                    rudmes_grid::LobKind::Binary => "bin",
                                    _ => "txt",
                                };
                                let path = dir.join(format!("rudmes_{safe_col}_r{}.{ext}", r + 1));
                                let _ = std::fs::write(&path, &raw_for_save);
                            }),
                    )
                    .when_some(open_target, |this, target| {
                        this.child(
                            Button::new("ve-open-target")
                                .outline()
                                .xsmall()
                                .label("Open")
                                .tooltip("Open URL or local file path")
                                .on_click(move |_, _, cx| {
                                    cx.open_url(&target);
                                }),
                        )
                    }),
            )
            .into_any_element()
    }
}

/// Writes image bytes to a private `0700`/`0600` temp file for native GPUI preview (`P3-16`).
fn write_private_lob_preview(
    bytes: &[u8],
    kind: rudmes_grid::LobKind,
) -> Option<std::path::PathBuf> {
    if bytes.is_empty() || bytes.len() > 16 * 1024 * 1024 {
        return None;
    }
    let ext = match kind {
        rudmes_grid::LobKind::Png => "png",
        rudmes_grid::LobKind::Jpeg => "jpg",
        rudmes_grid::LobKind::Gif => "gif",
        rudmes_grid::LobKind::WebP => "webp",
        rudmes_grid::LobKind::Svg => "svg",
        _ => return None,
    };
    let dir = std::env::temp_dir().join("rudmes_lob_preview");
    std::fs::create_dir_all(&dir).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let path = dir.join(format!("preview.{ext}"));
    std::fs::write(&path, bytes).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Some(path)
}

/// Zero-dependency PNG / GIF header dimension parser for inline LOB metadata (`P3-16`).
fn parse_image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    // PNG: 8-byte signature + IHDR chunk width/height big-endian at bytes 16..24.
    if bytes.len() >= 24 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return Some((w, h));
    }
    // GIF87a / GIF89a: little-endian u16 width/height at bytes 6..10.
    if bytes.len() >= 10 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        let w = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
        let h = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
        return Some((w, h));
    }
    None
}

/// Right-dock live Column Statistics & distribution bar panel (`P3-08`).
pub struct StatsPanel {
    focus_handle: FocusHandle,
    column_name: String,
    stats: Option<rudmes_grid::ColumnStats>,
}

impl std::fmt::Debug for StatsPanel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatsPanel")
            .field("column_name", &self.column_name)
            .finish_non_exhaustive()
    }
}

impl StatsPanel {
    #[must_use]
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            column_name: String::new(),
            stats: None,
        }
    }

    pub fn set_stats(
        &mut self,
        column_name: String,
        stats: rudmes_grid::ColumnStats,
        cx: &mut Context<Self>,
    ) {
        self.column_name = column_name;
        self.stats = Some(stats);
        cx.notify();
    }
}

impl EventEmitter<PanelEvent> for StatsPanel {}
impl Focusable for StatsPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl BasePanel for StatsPanel {
    fn panel_name(&self) -> &'static str {
        "stats"
    }
    fn closable(&self, _cx: &App) -> bool {
        false
    }
}
impl Panel for StatsPanel {
    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        SharedString::from("Stats")
    }
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(SharedString::from("Stats"))
    }
    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }
}
impl Render for StatsPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();
        let Some(s) = self.stats.clone() else {
            return div()
                .size_full()
                .bg(theme.sidebar)
                .child(render_empty_section(
                    "icons/cpu.svg",
                    "No column selected",
                    "Click any cell in the Data Grid to compute column stats and distribution.",
                    None,
                    cx,
                ))
                .into_any_element();
        };

        let max_bucket = s
            .histogram
            .iter()
            .map(|(_, c)| *c)
            .max()
            .unwrap_or(1)
            .max(1);
        v_flex()
            .size_full()
            .bg(theme.sidebar)
            .p_3()
            .gap_2()
            .font_family(mono)
            .font_features(tabular_nums())
            .text_xs()
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child(self.column_name.clone()),
            )
            .child(format!("Rows:     {}", s.row_count))
            .child(format!("Nulls:    {}", s.null_count))
            .child(format!("Distinct: {}", s.distinct_count))
            .when_some(s.min_num, |d, v| d.child(format!("Min:      {v:.4}")))
            .when_some(s.max_num, |d, v| d.child(format!("Max:      {v:.4}")))
            .when_some(s.avg, |d, v| d.child(format!("Avg:      {v:.4}")))
            .when_some(s.median, |d, v| d.child(format!("Median:   {v:.4}")))
            .when(!s.histogram.is_empty(), |d| {
                d.child(
                    v_flex()
                        .mt_2()
                        .gap_1()
                        .child(
                            div()
                                .text_color(theme.muted_foreground)
                                .child("Distribution"),
                        )
                        .children(s.histogram.iter().map(|(bound, count)| {
                            let pct = (*count as f32 / max_bucket as f32) * 140.0;
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(
                                    div()
                                        .w(px(pct.max(2.0)))
                                        .h(px(8.0))
                                        .rounded_sm()
                                        .bg(theme.accent),
                                )
                                .child(
                                    div()
                                        .text_color(theme.muted_foreground)
                                        .child(format!("{count} (≤{bound:.1})")),
                                )
                        })),
                )
            })
            .into_any_element()
    }
}

#[derive(Debug)]
pub struct OutputPanel {
    focus_handle: FocusHandle,
    log: SharedOutputLog,
}

impl OutputPanel {
    #[must_use]
    pub fn new(log: SharedOutputLog, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            log,
        }
    }
}
impl EventEmitter<PanelEvent> for OutputPanel {}
impl Focusable for OutputPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl BasePanel for OutputPanel {
    fn panel_name(&self) -> &'static str {
        "output"
    }
    fn closable(&self, _cx: &App) -> bool {
        false
    }
}
impl Panel for OutputPanel {
    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        SharedString::from("Output")
    }
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(SharedString::from("Output"))
    }
    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }
}
impl Render for OutputPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let entries = self.log.read().clone();
        v_flex()
            .size_full()
            .bg(theme.sidebar)
            .px_3()
            .py_2()
            .gap_1()
            .font_family(theme.mono_font_family.clone())
            .text_xs()
            .font_features(tabular_nums())
            .overflow_hidden()
            .children(entries.into_iter().rev().take(16).map(|entry| {
                let color = match entry.level {
                    OutputLevel::Info => theme.muted_foreground,
                    OutputLevel::Warn => theme.warning,
                    OutputLevel::Error => theme.danger,
                };
                h_flex()
                    .gap_2()
                    .items_baseline()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(theme.muted_foreground)
                            .child(entry.timestamp),
                    )
                    .child(div().text_color(color).child(entry.message))
            }))
    }
}

#[derive(Debug)]
pub struct WelcomePanel {
    focus_handle: FocusHandle,
}
impl WelcomePanel {
    #[must_use]
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
        }
    }
}
impl EventEmitter<PanelEvent> for WelcomePanel {}
impl Focusable for WelcomePanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl BasePanel for WelcomePanel {
    fn panel_name(&self) -> &'static str {
        "welcome"
    }
    fn closable(&self, _cx: &App) -> bool {
        false
    }
}
impl Panel for WelcomePanel {
    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        SharedString::from("Welcome")
    }
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(SharedString::from("Welcome"))
    }
    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }
}
impl Render for WelcomePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let is_dark = theme.mode.is_dark();
        let ink = brutal_ink(is_dark);
        let tint = brutal_tint(is_dark);
        let surface = theme.sidebar;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let mono = theme.mono_font_family.clone();

        v_flex()
            .size_full()
            .bg(theme.background)
            .items_center()
            .justify_center()
            .px_8()
            .py_6()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(780.0))
                    .gap_5()
                    .child(
                        // Asymmetric Neobrutalist hero container (Figma Cards + Elevation)
                        v_flex()
                            .w_full()
                            .p_6()
                            .gap_4()
                            .rounded(px(5.0))
                            .border_2()
                            .border_color(ink)
                            .bg(tint)
                            .shadow(brutal_shadow(is_dark, 5.0))
                            .child(
                                v_flex()
                                    .gap_2()
                                    .child(
                                        h_flex()
                                            .items_baseline()
                                            .justify_between()
                                            .flex_wrap()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_size(px(28.0))
                                                    .font_weight(gpui::FontWeight::EXTRA_BOLD)
                                                    .text_color(fg)
                                                    .child("rudmes"),
                                            )
                                            .child(
                                                div()
                                                    .px_2()
                                                    .py_0p5()
                                                    .rounded(px(3.0))
                                                    .border_1()
                                                    .border_color(ink)
                                                    .bg(surface)
                                                    .font_family(mono.clone())
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::MEDIUM)
                                                    .text_color(fg)
                                                    .child("PostgreSQL · MySQL · SQLite · DuckDB"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .max_w(px(560.0))
                                            .text_sm()
                                            .text_color(muted)
                                            .child(
                                                "Native Rust SQL workbench with lazy connections, disk-cached catalogs, and 120 FPS data grids.",
                                            ),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_3()
                                    .flex_wrap()
                                    .items_center()
                                    .child(
                                        Button::new("welcome-new-conn")
                                            .primary()
                                            .border_2()
                                            .border_color(ink)
                                            .shadow(brutal_shadow(is_dark, 3.0))
                                            .icon(Icon::empty().path("icons/plus.svg"))
                                            .label("New Connection")
                                            .tooltip(tooltip_with_shortcut(
                                                "New Connection",
                                                SHORTCUT_NEW_CONNECTION,
                                            ))
                                            .on_click(|_, window, cx| {
                                                window.dispatch_action(Box::new(NewConnection), cx)
                                            }),
                                    )
                                    .child(
                                        Button::new("welcome-demo-db")
                                            .outline()
                                            .bg(surface)
                                            .border_2()
                                            .border_color(ink)
                                            .shadow(brutal_shadow(is_dark, 3.0))
                                            .icon(Icon::empty().path("icons/play.svg"))
                                            .label("Try Demo Database")
                                            .tooltip("Create and introspect a sample SQLite database")
                                            .on_click(|_, window, cx| {
                                                window.dispatch_action(Box::new(TryDemoDb), cx)
                                            }),
                                    ),
                            ),
                    )
                    .child(
                        // Three tactile quick-start action cards
                        h_flex()
                            .w_full()
                            .gap_4()
                            .child(quick_action_card(
                                "welcome-card-console",
                                "icons/square-terminal.svg",
                                "SQL Console",
                                Some(SHORTCUT_NEW_CONSOLE),
                                "Write queries with syntax highlighting, autocomplete, and draft autosave.",
                                is_dark,
                                surface,
                                tint,
                                fg,
                                muted,
                                mono.clone(),
                                |window, cx| window.dispatch_action(Box::new(NewSqlConsole), cx),
                            ))
                            .child(quick_action_card(
                                "welcome-card-file",
                                "icons/folder-open.svg",
                                "Open Local File",
                                Some(SHORTCUT_OPEN_FILE),
                                "Inspect SQLite, DuckDB, CSV, TSV, JSON, or Excel directly in the grid.",
                                is_dark,
                                surface,
                                tint,
                                fg,
                                muted,
                                mono.clone(),
                                |window, cx| window.dispatch_action(Box::new(OpenFile), cx),
                            ))
                            .child(quick_action_card(
                                "welcome-card-import",
                                "icons/inbox.svg",
                                "Import DataGrip",
                                None,
                                "Import non-secret dataSources.xml configs; passwords stay in Keychain.",
                                is_dark,
                                surface,
                                tint,
                                fg,
                                muted,
                                mono.clone(),
                                |window, cx| window.dispatch_action(Box::new(ImportDataGrip), cx),
                            )),
                    )
                    .child(
                        // Keyboard shortcut strip with real clickable triggers
                        h_flex()
                            .w_full()
                            .px_4()
                            .py_2p5()
                            .rounded(px(4.0))
                            .border_2()
                            .border_color(ink)
                            .bg(surface)
                            .items_center()
                            .justify_between()
                            .flex_wrap()
                            .gap_3()
                            .child(
                                h_flex()
                                    .gap_4()
                                    .flex_wrap()
                                    .items_center()
                                    .text_xs()
                                    .text_color(fg)
                                    .child(shortcut_hint(
                                        "Commands",
                                        SHORTCUT_COMMAND_PALETTE,
                                        mono.clone(),
                                    ))
                                    .child(shortcut_hint(
                                        "Find Object",
                                        SHORTCUT_GOTO_OBJECT,
                                        mono.clone(),
                                    ))
                                    .child(shortcut_hint("Run SQL", SHORTCUT_EXECUTE, mono.clone()))
                                    .child(shortcut_hint("Settings", SHORTCUT_SETTINGS, mono)),
                            )
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .child(
                                        Button::new("welcome-settings-link")
                                            .outline()
                                            .xsmall()
                                            .border_1()
                                            .border_color(ink)
                                            .label("Themes")
                                            .tooltip(tooltip_with_shortcut(
                                                "Appearance & Keymap Settings",
                                                SHORTCUT_SETTINGS,
                                            ))
                                            .on_click(|_, window, cx| {
                                                window.dispatch_action(Box::new(OpenSettings), cx)
                                            }),
                                    )
                                    .child(
                                        Button::new("welcome-palette-link")
                                            .outline()
                                            .xsmall()
                                            .border_1()
                                            .border_color(ink)
                                            .icon(Icon::empty().path("icons/search.svg"))
                                            .label("All Commands")
                                            .tooltip(tooltip_with_shortcut(
                                                "Open Command Palette",
                                                SHORTCUT_COMMAND_PALETTE,
                                            ))
                                            .on_click(|_, window, cx| {
                                                window.dispatch_action(
                                                    Box::new(OpenCommandPalette),
                                                    cx,
                                                )
                                            }),
                                    ),
                            ),
                    ),
            )
    }
}

#[allow(clippy::too_many_arguments)]
fn quick_action_card(
    id: &'static str,
    icon_path: &'static str,
    title: &'static str,
    shortcut: Option<&'static str>,
    description: &'static str,
    is_dark: bool,
    surface: gpui::Hsla,
    hover_bg: gpui::Hsla,
    fg: gpui::Hsla,
    muted: gpui::Hsla,
    mono: SharedString,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let ink = brutal_ink(is_dark);
    v_flex()
        .id(id)
        .flex_1()
        .min_w(px(200.0))
        .p_4()
        .gap_2()
        .rounded(px(4.0))
        .border_2()
        .border_color(ink)
        .bg(surface)
        .shadow(brutal_shadow(is_dark, 3.0))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(Icon::empty().path(icon_path).small().text_color(fg))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(fg)
                                .child(title),
                        ),
                )
                .when_some(shortcut, |this, key| {
                    this.child(Kbd::label(key).font_family(mono))
                }),
        )
        .child(div().text_xs().text_color(muted).child(description))
}

fn shortcut_hint(label: &'static str, key: &'static str, mono: SharedString) -> impl IntoElement {
    h_flex()
        .gap_1p5()
        .items_center()
        .child(div().font_weight(gpui::FontWeight::MEDIUM).child(label))
        .child(Kbd::label(key).font_family(mono))
}
