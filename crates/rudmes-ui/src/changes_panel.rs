//! Database Changes Staging Panel (`P5-15`).
//!
//! Tracks pending local DDL and routine edits before batch-submitting them to
//! the target data source, copying the full migration script, or reverting.

use crate::theme::tabular_nums;
use gpui::{
    App, ClipboardItem, Context, EventEmitter, FocusHandle, Focusable, IntoElement, ParentElement,
    Render, SharedString, Styled, Window, div, prelude::FluentBuilder as _,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::dock::{BasePanel, Panel, PanelEvent};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Disableable as _, Sizable as _, h_flex, v_flex};
use std::rc::Rc;

/// Kind of staged schema/routine modification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Modified,
    Dropped,
}

impl ChangeKind {
    #[must_use]
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Added => "ADD",
            Self::Modified => "MOD",
            Self::Dropped => "DROP",
        }
    }
}

/// One pending local DDL change tracked in the staging panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedDdlChange {
    pub id: u64,
    pub object_name: String,
    pub kind: ChangeKind,
    pub sql: String,
    pub selected: bool,
}

pub type ApplyStagedDdlCb = Rc<dyn Fn(Vec<String>, &mut Window, &mut App)>;

/// Bottom-dock panel listing staged local DDL/routine changes.
pub struct DatabaseChangesPanel {
    focus_handle: FocusHandle,
    changes: Vec<StagedDdlChange>,
    next_id: u64,
    on_apply: Option<ApplyStagedDdlCb>,
}

impl std::fmt::Debug for DatabaseChangesPanel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DatabaseChangesPanel")
            .field("count", &self.changes.len())
            .finish_non_exhaustive()
    }
}

impl DatabaseChangesPanel {
    pub fn new(on_apply: Option<ApplyStagedDdlCb>, cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            changes: Vec::new(),
            next_id: 1,
            on_apply,
        }
    }

    /// Stages a new DDL change for batch review and submission.
    pub fn stage_change(
        &mut self,
        object_name: impl Into<String>,
        kind: ChangeKind,
        sql: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        self.changes.push(StagedDdlChange {
            id: self.next_id,
            object_name: object_name.into(),
            kind,
            sql: sql.into(),
            selected: true,
        });
        self.next_id += 1;
        cx.notify();
    }

    /// Returns all currently checked SQL statements in staging order.
    #[must_use]
    pub fn selected_sql(&self) -> Vec<String> {
        self.changes
            .iter()
            .filter(|c| c.selected)
            .map(|c| c.sql.clone())
            .collect()
    }

    /// Clears applied/reverted changes.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.changes.clear();
        cx.notify();
    }
}

impl EventEmitter<PanelEvent> for DatabaseChangesPanel {}
impl Focusable for DatabaseChangesPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}
impl BasePanel for DatabaseChangesPanel {
    fn panel_name(&self) -> &'static str {
        "database_changes"
    }
    fn closable(&self, _cx: &App) -> bool {
        false
    }
}
impl Panel for DatabaseChangesPanel {
    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        SharedString::from(format!("Changes ({})", self.changes.len()))
    }
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(SharedString::from("Changes"))
    }
    fn inner_padding(&self, _cx: &App) -> bool {
        false
    }
}

impl Render for DatabaseChangesPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();
        let selected_sql = self.selected_sql();
        let combined = selected_sql.join("\n\n");
        let on_apply = self.on_apply.clone();

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_2()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .font_features(tabular_nums())
                            .child(format!(
                                "Staged DDL Changes ({} selected / {})",
                                selected_sql.len(),
                                self.changes.len()
                            )),
                    )
                    .child(
                        h_flex()
                            .ml_auto()
                            .gap_1()
                            .child(
                                Button::new("chg-copy")
                                    .ghost()
                                    .xsmall()
                                    .label("Copy SQL")
                                    .disabled(combined.is_empty())
                                    .on_click(move |_, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            combined.clone(),
                                        ));
                                    }),
                            )
                            .child(
                                Button::new("chg-revert")
                                    .ghost()
                                    .xsmall()
                                    .label("Revert Selected")
                                    .disabled(selected_sql.is_empty())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.changes.retain(|c| !c.selected);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("chg-apply")
                                    .primary()
                                    .xsmall()
                                    .label("Submit Batch")
                                    .disabled(selected_sql.is_empty())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let batch = this.selected_sql();
                                        if let Some(cb) = &on_apply
                                            && !batch.is_empty()
                                        {
                                            cb(batch, window, cx);
                                            this.changes.retain(|c| !c.selected);
                                            cx.notify();
                                        }
                                    })),
                            ),
                    ),
            )
            .when(self.changes.is_empty(), |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("No staged DDL changes yet. Use Modify Table or Schema Diff to queue migrations safely."),
                )
            })
            .children(self.changes.iter().enumerate().map(|(idx, chg)| {
                let badge_color = match chg.kind {
                    ChangeKind::Added => theme.success,
                    ChangeKind::Modified => theme.warning,
                    ChangeKind::Dropped => theme.danger,
                };
                h_flex()
                    .gap_2()
                    .items_center()
                    .p_1p5()
                    .rounded_sm()
                    .bg(theme.muted)
                    .child(
                        Button::new(("chg-tgl", idx))
                            .ghost()
                            .xsmall()
                            .label(if chg.selected { "[x]" } else { "[ ]" })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(item) = this.changes.get_mut(idx) {
                                    item.selected = !item.selected;
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(badge_color)
                            .child(chg.kind.badge()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child(chg.object_name.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .font_family(mono.clone())
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .truncate()
                            .child(chg.sql.replace('\n', " ")),
                    )
            }))
    }
}
