//! SQL Notebook Mode (`P7-01`).
//!
//! Renders an interactive sequence of Markdown note cells and executable SQL
//! cells with inline tabular output previews, cell reordering, and `.sql.md`
//! export.

use crate::theme::tabular_nums;
use gpui::{
    App, AppContext as _, ClipboardItem, Context, EventEmitter, FocusHandle, Focusable,
    IntoElement, ParentElement, Render, SharedString, Styled, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::dock::{BasePanel, Panel, PanelEvent};
use gpui_component::input::{Input, InputState};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Sizable as _, h_flex, v_flex};
use std::rc::Rc;

/// Type of cell in a SQL Notebook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotebookCellKind {
    Markdown,
    Sql,
}

/// Captured inline output preview for one executed SQL notebook cell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotebookCellOutput {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub status: String,
    pub is_error: bool,
}

/// Single cell state in [`SqlNotebookPanel`].
#[derive(Debug)]
struct NotebookCell {
    id: u64,
    kind: NotebookCellKind,
    editor: gpui::Entity<InputState>,
    output: Option<NotebookCellOutput>,
}

pub type NotebookRunSqlCb = Rc<dyn Fn(u64, String, &mut Window, &mut App)>;

/// Dockable SQL Notebook Panel combining Markdown documentation and executable SQL cells.
pub struct SqlNotebookPanel {
    focus_handle: FocusHandle,
    cells: Vec<NotebookCell>,
    next_id: u64,
    on_run_sql: Option<NotebookRunSqlCb>,
}

impl std::fmt::Debug for SqlNotebookPanel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlNotebookPanel")
            .field("cells", &self.cells.len())
            .finish_non_exhaustive()
    }
}

impl SqlNotebookPanel {
    pub fn new(
        on_run_sql: Option<NotebookRunSqlCb>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut panel = Self {
            focus_handle: cx.focus_handle(),
            cells: Vec::new(),
            next_id: 1,
            on_run_sql,
        };
        panel.add_cell(
            NotebookCellKind::Markdown,
            "# SQL Analysis Notebook\nDocument hypotheses and run SQL blocks inline.",
            window,
            cx,
        );
        panel.add_cell(
            NotebookCellKind::Sql,
            "SELECT 1 AS ok, 'rudmes notebook' AS engine;",
            window,
            cx,
        );
        panel
    }

    pub fn add_cell(
        &mut self,
        kind: NotebookCellKind,
        initial: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = initial.to_string();
        let placeholder = match kind {
            NotebookCellKind::Markdown => "Markdown note…",
            NotebookCellKind::Sql => "SELECT …",
        };
        let editor = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .default_value(text)
        });
        self.cells.push(NotebookCell {
            id: self.next_id,
            kind,
            editor,
            output: None,
        });
        self.next_id += 1;
        cx.notify();
    }

    /// Updates inline output for a previously executed cell ID.
    pub fn set_cell_output(
        &mut self,
        cell_id: u64,
        output: NotebookCellOutput,
        cx: &mut Context<Self>,
    ) {
        if let Some(cell) = self.cells.iter_mut().find(|c| c.id == cell_id) {
            cell.output = Some(output);
            cx.notify();
        }
    }

    /// Exports all notebook cells into portable `.sql.md` markdown.
    #[must_use]
    pub fn export_markdown(&self, cx: &App) -> String {
        let mut out = String::new();
        for (idx, cell) in self.cells.iter().enumerate() {
            if idx > 0 {
                out.push_str("\n\n");
            }
            let body = cell.editor.read(cx).value().to_string();
            match cell.kind {
                NotebookCellKind::Markdown => out.push_str(&body),
                NotebookCellKind::Sql => {
                    out.push_str("```sql\n");
                    out.push_str(&body);
                    out.push_str("\n```");
                }
            }
        }
        out
    }
}

impl EventEmitter<PanelEvent> for SqlNotebookPanel {}
impl Focusable for SqlNotebookPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl BasePanel for SqlNotebookPanel {
    fn panel_name(&self) -> &'static str {
        "sql_notebook"
    }
    fn closable(&self, _cx: &App) -> bool {
        true
    }
}
impl Panel for SqlNotebookPanel {
    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        SharedString::from("Notebook")
    }
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(SharedString::from("Notebook"))
    }
    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }
}

impl Render for SqlNotebookPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();
        let md_export = self.export_markdown(cx);
        let on_run = self.on_run_sql.clone();
        let cell_count = self.cells.len();

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_3()
            .gap_2()
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child("SQL Notebook"),
                    )
                    .child(
                        h_flex()
                            .ml_auto()
                            .gap_1()
                            .child(
                                Button::new("nb-add-sql")
                                    .outline()
                                    .xsmall()
                                    .label("+ SQL")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_cell(NotebookCellKind::Sql, "", window, cx);
                                    })),
                            )
                            .child(
                                Button::new("nb-add-md")
                                    .outline()
                                    .xsmall()
                                    .label("+ Note")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.add_cell(NotebookCellKind::Markdown, "", window, cx);
                                    })),
                            )
                            .child(
                                Button::new("nb-export-md")
                                    .ghost()
                                    .xsmall()
                                    .label("Copy .sql.md")
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            md_export.clone(),
                                        ));
                                    }),
                            ),
                    ),
            )
            .children(self.cells.iter().enumerate().map(|(idx, cell)| {
                let cell_id = cell.id;
                let kind = cell.kind;
                let editor = cell.editor.clone();
                let output = cell.output.clone();
                let run_cb = on_run.clone();

                v_flex()
                    .gap_1p5()
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.sidebar)
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(if kind == NotebookCellKind::Sql {
                                        theme.primary
                                    } else {
                                        theme.muted_foreground
                                    })
                                    .child(if kind == NotebookCellKind::Sql {
                                        format!("SQL [{}]", idx + 1)
                                    } else {
                                        format!("MD [{}]", idx + 1)
                                    }),
                            )
                            .child(
                                h_flex()
                                    .ml_auto()
                                    .gap_1()
                                    .when(kind == NotebookCellKind::Sql, |d| {
                                        d.child(
                                            Button::new(("nb-run", idx))
                                                .primary()
                                                .xsmall()
                                                .label("Run")
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        let Some(cell) = this.cells.get(idx) else {
                                                            return;
                                                        };
                                                        let sql = cell
                                                            .editor
                                                            .read(cx)
                                                            .value()
                                                            .to_string();
                                                        if let Some(cb) = &run_cb {
                                                            cb(cell_id, sql, window, cx);
                                                        }
                                                    },
                                                )),
                                        )
                                    })
                                    .when(idx > 0, |d| {
                                        d.child(
                                            Button::new(("nb-up", idx))
                                                .ghost()
                                                .xsmall()
                                                .label("Up")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if idx > 0 && idx < this.cells.len() {
                                                        this.cells.swap(idx, idx - 1);
                                                        cx.notify();
                                                    }
                                                })),
                                        )
                                    })
                                    .when(idx + 1 < cell_count, |d| {
                                        d.child(
                                            Button::new(("nb-dn", idx))
                                                .ghost()
                                                .xsmall()
                                                .label("Dn")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if idx + 1 < this.cells.len() {
                                                        this.cells.swap(idx, idx + 1);
                                                        cx.notify();
                                                    }
                                                })),
                                        )
                                    })
                                    .child(
                                        Button::new(("nb-del", idx))
                                            .ghost()
                                            .xsmall()
                                            .label("Del")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if idx < this.cells.len() {
                                                    this.cells.remove(idx);
                                                    cx.notify();
                                                }
                                            })),
                                    ),
                            ),
                    )
                    .child(Input::new(&editor).xsmall())
                    .when_some(output, |d, out| {
                        d.child(
                            v_flex()
                                .p_1p5()
                                .gap_1()
                                .rounded_sm()
                                .bg(theme.muted)
                                .child(
                                    div()
                                        .text_xs()
                                        .font_features(tabular_nums())
                                        .text_color(if out.is_error {
                                            theme.danger
                                        } else {
                                            theme.success
                                        })
                                        .child(out.status),
                                )
                                .when(!out.columns.is_empty(), |t| {
                                    t.child(
                                        div()
                                            .font_family(mono.clone())
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(theme.foreground)
                                            .child(out.columns.join(" | ")),
                                    )
                                })
                                .children(out.rows.iter().take(12).map(|row| {
                                    div()
                                        .font_family(mono.clone())
                                        .font_features(tabular_nums())
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .truncate()
                                        .child(row.join(" | "))
                                })),
                        )
                    })
            }))
    }
}
