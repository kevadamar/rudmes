//! Popups for Schema-Aware Autocomplete (`P4-02`), Quick-Fix Intentions (`Alt+Enter`,
//! `P4-09`/`P4-10`), and 14 Built-in Live Templates (`P4-12`).

use gpui::{
    App, IntoElement as _, ParentElement as _, SharedString, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Sizable as _, WindowExt as _, h_flex, v_flex};
use rudmes_sql::{CompletionItem, LiveTemplate};
use std::rc::Rc;

pub type InsertTextCb = Rc<dyn Fn(String, &mut Window, &mut App)>;

/// Displays schema-aware completion suggestions (alias-filtered columns + FK `JOIN ... ON`).
pub fn open_completion_dialog(
    items: Vec<CompletionItem>,
    on_insert: InsertTextCb,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();

        dialog
            .title("SQL Completion")
            .width(px(540.0))
            .child(if items.is_empty() {
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("No matching schema objects or keywords at caret.")
                    .into_any_element()
            } else {
                v_flex()
                    .max_h(px(320.0))
                    .overflow_hidden()
                    .gap_1()
                    .children(items.iter().take(25).enumerate().map(|(ix, item)| {
                        let text = item.insert_text.clone();
                        let cb = on_insert.clone();
                        h_flex()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .border_1()
                            .border_color(theme.border)
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .font_family(mono.clone())
                                    .text_xs()
                                    .text_color(theme.foreground)
                                    .truncate()
                                    .child(item.label.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(item.detail.clone()),
                            )
                            .child(
                                Button::new(SharedString::from(format!("comp-{ix}")))
                                    .xsmall()
                                    .ghost()
                                    .label("Insert")
                                    .on_click(move |_, w, cx| {
                                        w.close_dialog(cx);
                                        cb(text.clone(), w, cx);
                                    }),
                            )
                    }))
                    .into_any_element()
            })
            .footer(
                h_flex().w_full().justify_end().child(
                    Button::new("comp-close")
                        .ghost()
                        .xsmall()
                        .label("Close")
                        .on_click(|_, w, cx| w.close_dialog(cx)),
                ),
            )
    });
}

/// Lists built-in SQL Live Templates (`P4-12`) for 1-click insertion into the active console.
pub fn open_templates_dialog(
    templates: Vec<LiveTemplate>,
    on_insert: InsertTextCb,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();

        dialog
            .title("SQL Live Templates (14 built-in)")
            .width(px(560.0))
            .child(
                v_flex()
                    .max_h(px(360.0))
                    .overflow_hidden()
                    .gap_1()
                    .children(templates.iter().enumerate().map(|(ix, t)| {
                        let body = t.body.clone();
                        let cb = on_insert.clone();
                        h_flex()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .border_1()
                            .border_color(theme.border)
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .w(px(64.0))
                                    .font_family(mono.clone())
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_xs()
                                    .text_color(theme.primary)
                                    .child(t.trigger.clone()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .text_color(theme.foreground)
                                    .truncate()
                                    .child(t.description.clone()),
                            )
                            .child(
                                Button::new(SharedString::from(format!("tpl-{ix}")))
                                    .xsmall()
                                    .outline()
                                    .label("Insert")
                                    .on_click(move |_, w, cx| {
                                        w.close_dialog(cx);
                                        cb(body.clone(), w, cx);
                                    }),
                            )
                    })),
            )
            .footer(
                h_flex().w_full().justify_end().child(
                    Button::new("tpl-close")
                        .ghost()
                        .xsmall()
                        .label("Close")
                        .on_click(|_, w, cx| w.close_dialog(cx)),
                ),
            )
    });
}

/// Lists available Quick-Fix Intentions (`Alt+Enter`, `P4-09`, `P4-10`) for the current SQL.
pub fn open_intentions_dialog(
    options: Vec<(String, String)>,
    on_apply: InsertTextCb,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();

        dialog
            .title("Quick-Fix Intentions (⌥↩)")
            .width(px(580.0))
            .child(if options.is_empty() {
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("No automatic rewrites apply to the current statement.")
                    .into_any_element()
            } else {
                v_flex()
                    .gap_1p5()
                    .children(options.iter().enumerate().map(|(ix, (label, rewritten))| {
                        let sql = rewritten.clone();
                        let cb = on_apply.clone();
                        v_flex()
                            .p_2()
                            .rounded_sm()
                            .border_1()
                            .border_color(theme.border)
                            .gap_1()
                            .child(
                                h_flex()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(theme.foreground)
                                            .child(label.clone()),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!("int-{ix}")))
                                            .xsmall()
                                            .primary()
                                            .label("Apply")
                                            .on_click(move |_, w, cx| {
                                                w.close_dialog(cx);
                                                cb(sql.clone(), w, cx);
                                            }),
                                    ),
                            )
                            .when(!rewritten.is_empty(), |d| {
                                d.child(
                                    div()
                                        .font_family(mono.clone())
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .truncate()
                                        .child(rewritten.replace('\n', " ")),
                                )
                            })
                    }))
                    .into_any_element()
            })
            .footer(
                h_flex().w_full().justify_end().child(
                    Button::new("int-close")
                        .ghost()
                        .xsmall()
                        .label("Close")
                        .on_click(|_, w, cx| w.close_dialog(cx)),
                ),
            )
    });
}
