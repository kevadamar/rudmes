//! Modals for Data Grid workflows:
//! - In-place cell editor + quick actions + TSV multi-cell paste (`P3-12`, `P3-14`)
//! - Dialect-aware DML Preview (`P3-13`)
//! - Cell Comparison Diff (`P3-09`, backed by `similar`)
//! - Columns List fuzzy popup (`Cmd+F12`, `P3-06`)
//! - Foreign Key Jump selector (`P3-17`)
//! - Show Query dialog (`P3-18`)
//! - Direct local CSV/TSV/JSON/JSONL loader dialog (`P3-19`)

use crate::theme::tabular_nums;
use gpui::{
    App, AppContext as _, IntoElement as _, ParentElement as _, SharedString, Styled as _, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use rudmes_core::{ColumnMeta, SqlValue};
use rudmes_grid::{CellPatch, DiffKind, FkJumpTarget, compare_cells};
use std::rc::Rc;

pub type CellApplyCb = Rc<dyn Fn(CellPatch, &mut Window, &mut App)>;
pub type PasteTsvCb = Rc<dyn Fn(String, &mut Window, &mut App)>;
pub type SubmitCb = Rc<dyn Fn(&mut Window, &mut App)>;
pub type StringWindowCb = Rc<dyn Fn(String, &mut Window, &mut App)>;
pub type ColumnActionCb = Rc<dyn Fn(ColumnAction, &mut Window, &mut App)>;
pub type FkJumpCb = Rc<dyn Fn(FkJumpTarget, &mut Window, &mut App)>;

/// Opens the inline cell editor dialog with quick actions (`NULL`, `DEFAULT`, `UUID`, `NOW`, SQL Expr)
/// and TSV multi-cell paste support (`P3-12`, `P3-14`).
#[allow(clippy::too_many_arguments)]
pub fn open_cell_edit_dialog(
    meta: ColumnMeta,
    current_display: String,
    is_null: bool,
    on_apply: CellApplyCb,
    on_paste_tsv: PasteTsvCb,
    window: &mut Window,
    cx: &mut App,
) {
    let initial = if is_null {
        String::new()
    } else {
        current_display
    };
    let input = cx.new(|cx| InputState::new(window, cx).default_value(initial));
    let is_bool = meta.data_type.to_ascii_lowercase().contains("bool");
    let col_label = format!("{} ({})", meta.name, meta.data_type);

    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let inp_save = input.clone();
        let inp_expr = input.clone();
        let inp_tsv = input.clone();
        let ap_save = on_apply.clone();
        let ap_expr = on_apply.clone();
        let ap_null = on_apply.clone();
        let ap_def = on_apply.clone();
        let ap_uuid = on_apply.clone();
        let ap_now = on_apply.clone();
        let ap_true = on_apply.clone();
        let ap_false = on_apply.clone();
        let paste_cb = on_paste_tsv.clone();

        dialog
            .title(format!("Edit Cell — {col_label}"))
            .width(px(500.0))
            .child(
                v_flex()
                    .gap_2p5()
                    .child(Input::new(&input).xsmall())
                    .child(
                        h_flex()
                            .gap_1()
                            .flex_wrap()
                            .child(
                                Button::new("ce-null")
                                    .outline()
                                    .xsmall()
                                    .label("Set NULL")
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        ap_null(CellPatch::Null, window, cx);
                                    }),
                            )
                            .child(
                                Button::new("ce-def")
                                    .outline()
                                    .xsmall()
                                    .label("DEFAULT")
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        ap_def(CellPatch::DefaultValue, window, cx);
                                    }),
                            )
                            .child(
                                Button::new("ce-uuid")
                                    .outline()
                                    .xsmall()
                                    .label("Random UUID")
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        ap_uuid(
                                            CellPatch::Value(SqlValue::Uuid(
                                                rudmes_grid::random_uuid(),
                                            )),
                                            window,
                                            cx,
                                        );
                                    }),
                            )
                            .child(
                                Button::new("ce-now")
                                    .outline()
                                    .xsmall()
                                    .label("NOW()")
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        ap_now(
                                            CellPatch::SqlExpression("CURRENT_TIMESTAMP".into()),
                                            window,
                                            cx,
                                        );
                                    }),
                            )
                            .when(is_bool, |this| {
                                this.child(
                                    Button::new("ce-true")
                                        .outline()
                                        .xsmall()
                                        .label("true")
                                        .on_click(move |_, window, cx| {
                                            window.close_dialog(cx);
                                            ap_true(
                                                CellPatch::Value(SqlValue::Bool(true)),
                                                window,
                                                cx,
                                            );
                                        }),
                                )
                                .child(
                                    Button::new("ce-false")
                                        .outline()
                                        .xsmall()
                                        .label("false")
                                        .on_click(move |_, window, cx| {
                                            window.close_dialog(cx);
                                            ap_false(
                                                CellPatch::Value(SqlValue::Bool(false)),
                                                window,
                                                cx,
                                            );
                                        }),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("Tip: paste tab-separated values to fill multiple rows/cols."),
                    ),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("ce-expr")
                                    .ghost()
                                    .xsmall()
                                    .label("As SQL Expr")
                                    .on_click(move |_, window, cx| {
                                        let v = inp_expr.read(cx).value().to_string();
                                        window.close_dialog(cx);
                                        ap_expr(CellPatch::SqlExpression(v), window, cx);
                                    }),
                            )
                            .child(
                                Button::new("ce-tsv")
                                    .ghost()
                                    .xsmall()
                                    .label("Paste TSV")
                                    .on_click(move |_, window, cx| {
                                        let v = inp_tsv.read(cx).value().to_string();
                                        window.close_dialog(cx);
                                        paste_cb(v, window, cx);
                                    }),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(
                                Button::new("ce-cancel")
                                    .ghost()
                                    .xsmall()
                                    .label("Cancel")
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                            .child(
                                Button::new("ce-save")
                                    .primary()
                                    .xsmall()
                                    .label("Stage Edit")
                                    .on_click(move |_, window, cx| {
                                        let v = inp_save.read(cx).value().to_string();
                                        window.close_dialog(cx);
                                        ap_save(CellPatch::Value(SqlValue::Text(v)), window, cx);
                                    }),
                            ),
                    ),
            )
    });
}

/// Shows generated dialect-aware DML preview before submitting changes (`P3-13`).
pub fn open_dml_preview_dialog(
    statements: Vec<String>,
    on_submit: SubmitCb,
    on_open_console: StringWindowCb,
    window: &mut Window,
    cx: &mut App,
) {
    let joined = statements.join("\n");
    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();
        let submit = on_submit.clone();
        let to_con = on_open_console.clone();
        let script_copy = joined.clone();

        dialog
            .title(format!("DML Preview ({} statement(s))", statements.len()))
            .width(px(620.0))
            .child(
                div()
                    .p_2p5()
                    .max_h(px(320.0))
                    .overflow_hidden()
                    .rounded_md()
                    .bg(theme.muted)
                    .border_1()
                    .border_color(theme.border)
                    .font_family(mono)
                    .text_xs()
                    .text_color(theme.foreground)
                    .child(joined.clone()),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_between()
                    .gap_2()
                    .child(
                        Button::new("dml-console")
                            .outline()
                            .xsmall()
                            .label("Open in SQL Console")
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                to_con(script_copy.clone(), window, cx);
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(
                                Button::new("dml-cancel")
                                    .ghost()
                                    .xsmall()
                                    .label("Cancel")
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                            .child(
                                Button::new("dml-submit")
                                    .primary()
                                    .xsmall()
                                    .label("Submit Changes")
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        submit(window, cx);
                                    }),
                            ),
                    ),
            )
    });
}

/// Side-by-side color-coded line diff for 2 selected cells (`P3-09`).
pub fn open_compare_cells_dialog(
    left_label: String,
    left_val: String,
    right_label: String,
    right_val: String,
    window: &mut Window,
    cx: &mut App,
) {
    let lines = compare_cells(&left_val, &right_val);
    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();

        dialog
            .title(format!("Compare Cells: {left_label} ↔ {right_label}"))
            .width(px(640.0))
            .child(
                v_flex()
                    .max_h(px(360.0))
                    .overflow_hidden()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .font_family(mono)
                    .font_features(tabular_nums())
                    .text_xs()
                    .children(lines.iter().take(120).map(|l| {
                        let (prefix, color) = match l.kind {
                            DiffKind::Equal => (" ", theme.foreground),
                            DiffKind::Removed => ("-", theme.danger),
                            DiffKind::Added => ("+", theme.success),
                        };
                        div()
                            .px_2()
                            .py_0p5()
                            .text_color(color)
                            .child(format!("{prefix} {}", l.content))
                    })),
            )
            .footer(
                h_flex().w_full().justify_end().child(
                    Button::new("cmp-close")
                        .outline()
                        .xsmall()
                        .label("Close")
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
    });
}

/// Action emitted by the `ColumnsList` popup (`Cmd+F12`, `P3-06`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnAction {
    Pin(usize),
    UnpinAll,
    ToggleHide(usize),
    ShowAll,
    AutoFit(usize),
    MoveLeft(usize),
    CopyNames,
    CopyNamesAndTypes,
}

/// Opens the `ColumnsList` popup (`Cmd+F12`) for quick column pin/hide/auto-fit/copy.
pub fn open_columns_list_dialog(
    columns: Vec<(usize, String, String, bool)>,
    on_action: ColumnActionCb,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();
        let act_show = on_action.clone();
        let act_unpin = on_action.clone();
        let act_cn = on_action.clone();
        let act_cnt = on_action.clone();

        dialog
            .title("Columns (⌘F12)")
            .width(px(540.0))
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("cols-show-all")
                                    .outline()
                                    .xsmall()
                                    .label("Show All")
                                    .on_click(move |_, w, cx| {
                                        act_show(ColumnAction::ShowAll, w, cx);
                                        w.close_dialog(cx);
                                    }),
                            )
                            .child(
                                Button::new("cols-unpin-all")
                                    .outline()
                                    .xsmall()
                                    .label("Unpin All")
                                    .on_click(move |_, w, cx| {
                                        act_unpin(ColumnAction::UnpinAll, w, cx);
                                        w.close_dialog(cx);
                                    }),
                            )
                            .child(
                                Button::new("cols-copy-n")
                                    .ghost()
                                    .xsmall()
                                    .label("Copy Names")
                                    .on_click(move |_, w, cx| {
                                        act_cn(ColumnAction::CopyNames, w, cx);
                                        w.close_dialog(cx);
                                    }),
                            )
                            .child(
                                Button::new("cols-copy-nt")
                                    .ghost()
                                    .xsmall()
                                    .label("Copy Names+Types")
                                    .on_click(move |_, w, cx| {
                                        act_cnt(ColumnAction::CopyNamesAndTypes, w, cx);
                                        w.close_dialog(cx);
                                    }),
                            ),
                    )
                    .child(
                        v_flex()
                            .max_h(px(300.0))
                            .overflow_hidden()
                            .gap_1()
                            .children(columns.iter().map(|(ix, name, dtype, hidden)| {
                                let i = *ix;
                                let a_pin = on_action.clone();
                                let a_hide = on_action.clone();
                                let a_fit = on_action.clone();
                                let a_mv = on_action.clone();
                                h_flex()
                                    .px_2()
                                    .py_1()
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(theme.border)
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_xs()
                                            .font_family(mono.clone())
                                            .text_color(if *hidden {
                                                theme.muted_foreground
                                            } else {
                                                theme.foreground
                                            })
                                            .child(format!("{name} • {dtype}")),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!("c-pin-{i}")))
                                            .xsmall()
                                            .ghost()
                                            .label("Pin")
                                            .on_click(move |_, w, cx| {
                                                a_pin(ColumnAction::Pin(i), w, cx);
                                            }),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!("c-fit-{i}")))
                                            .xsmall()
                                            .ghost()
                                            .label("Fit")
                                            .on_click(move |_, w, cx| {
                                                a_fit(ColumnAction::AutoFit(i), w, cx);
                                            }),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!("c-mv-{i}")))
                                            .xsmall()
                                            .ghost()
                                            .label("←")
                                            .on_click(move |_, w, cx| {
                                                a_mv(ColumnAction::MoveLeft(i), w, cx);
                                            }),
                                    )
                                    .child(
                                        Button::new(SharedString::from(format!("c-hd-{i}")))
                                            .xsmall()
                                            .ghost()
                                            .label(if *hidden { "Show" } else { "Hide" })
                                            .on_click(move |_, w, cx| {
                                                a_hide(ColumnAction::ToggleHide(i), w, cx);
                                            }),
                                    )
                            })),
                    ),
            )
            .footer(
                h_flex().w_full().justify_end().child(
                    Button::new("cols-done")
                        .primary()
                        .xsmall()
                        .label("Done")
                        .on_click(|_, w, cx| w.close_dialog(cx)),
                ),
            )
    });
}

/// Opens the FK Jump picker modal (`GotoReferencedResult` & `GotoReferencingResult`, `P3-17`).
pub fn open_fk_jumps_dialog(
    targets: Vec<FkJumpTarget>,
    on_jump: FkJumpCb,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();

        dialog
            .title("Foreign Key Navigation (⌘B)")
            .width(px(520.0))
            .child(if targets.is_empty() {
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("No physical or virtual foreign key links found for this cell.")
                    .into_any_element()
            } else {
                v_flex()
                    .gap_1p5()
                    .children(targets.iter().enumerate().map(|(ix, t)| {
                        let target = t.clone();
                        let jump = on_jump.clone();
                        h_flex()
                            .px_2()
                            .py_1p5()
                            .rounded_sm()
                            .border_1()
                            .border_color(theme.border)
                            .gap_2()
                            .items_center()
                            .child(
                                Icon::empty()
                                    .path("icons/search.svg")
                                    .xsmall()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.foreground)
                                            .child(t.label.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_family(mono.clone())
                                            .text_color(theme.muted_foreground)
                                            .truncate()
                                            .child(t.sql.clone()),
                                    ),
                            )
                            .child(
                                Button::new(SharedString::from(format!("fk-go-{ix}")))
                                    .primary()
                                    .xsmall()
                                    .label("Open")
                                    .on_click(move |_, w, cx| {
                                        w.close_dialog(cx);
                                        jump(target.clone(), w, cx);
                                    }),
                            )
                    }))
                    .into_any_element()
            })
            .footer(
                h_flex().w_full().justify_end().child(
                    Button::new("fk-close")
                        .ghost()
                        .xsmall()
                        .label("Close")
                        .on_click(|_, w, cx| w.close_dialog(cx)),
                ),
            )
    });
}

/// Shows the SQL backing a Data Grid tab with Copy / Open-in-Console actions (`P3-18`).
pub fn open_query_preview_dialog(
    sql: String,
    on_open_console: StringWindowCb,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let copy_sql = sql.clone();
        let con_sql = sql.clone();
        let to_con = on_open_console.clone();

        dialog
            .title("Query for Result Set")
            .width(px(560.0))
            .child(
                div()
                    .p_2p5()
                    .rounded_md()
                    .bg(theme.muted)
                    .border_1()
                    .border_color(theme.border)
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .text_color(theme.foreground)
                    .child(sql.clone()),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_1p5()
                    .child(
                        Button::new("qp-copy")
                            .outline()
                            .xsmall()
                            .label("Copy SQL")
                            .on_click(move |_, w, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    copy_sql.clone(),
                                ));
                                w.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("qp-con")
                            .primary()
                            .xsmall()
                            .label("Open in Console")
                            .on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                to_con(con_sql.clone(), w, cx);
                            }),
                    ),
            )
    });
}

/// Prompts for a local `.csv`, `.tsv`, `.json`, or `.jsonl` file path (`P3-19`).
pub fn open_local_file_dialog(on_open: StringWindowCb, window: &mut Window, cx: &mut App) {
    let input = cx.new(|cx| {
        InputState::new(window, cx).placeholder("/path/to/data.csv (.tsv, .json, .jsonl)")
    });
    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let inp = input.clone();
        let cb = on_open.clone();

        dialog
            .title("Open Local Data File or SQLite DB")
            .width(px(500.0))
            .child(
                v_flex().gap_2().child(Input::new(&input).xsmall()).child(
                    div().text_xs().text_color(theme.muted_foreground).child(
                        "Supports .csv, .tsv, .json, .jsonl directly in the 120 FPS Data Grid.",
                    ),
                ),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_1p5()
                    .child(
                        Button::new("lf-cancel")
                            .ghost()
                            .xsmall()
                            .label("Cancel")
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    )
                    .child(
                        Button::new("lf-open")
                            .primary()
                            .xsmall()
                            .label("Open in Grid")
                            .on_click(move |_, w, cx| {
                                let p = inp.read(cx).value().trim().to_string();
                                w.close_dialog(cx);
                                if !p.is_empty() {
                                    cb(p, w, cx);
                                }
                            }),
                    ),
            )
    });
}
