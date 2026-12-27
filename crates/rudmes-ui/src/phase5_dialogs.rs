//! Phase 5 UI dialogs:
//! - Export Data Dialog & Clipboard Extractor Switcher (`P5-02`)
//! - Visual Modify Table / Object Dialog (`Cmd+F6`, `P5-09`)
//! - Visual Modify Grants / Privileges Dialog (`P5-10`)
//! - Schema Diff Viewer (`P5-12`)

use crate::theme::{brutal_ink, brutal_shadow, brutal_tint};
use gpui::{
    App, AppContext as _, ParentElement as _, SharedString, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use rudmes_core::DialectId;
use rudmes_grid::ChunkedColumnStore;
use rudmes_introspect::{
    DiffStatus, SchemaDiffEntry, TableModification, build_migration_script, plan_alter_table,
    plan_grant_statement,
};
use rudmes_io::{CsvOptions, ExtractorFormat, export_to_file, extract_text};
use rudmes_storage::CachedColumn;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

pub type RunScriptCb = Rc<dyn Fn(String, &mut Window, &mut App)>;

fn default_export_path(table_name: &str, ext: &str) -> String {
    let base = if table_name.trim().is_empty() {
        "query_result"
    } else {
        table_name.trim()
    };
    if let Some(home) = std::env::var_os("HOME") {
        let dl = PathBuf::from(&home).join("Downloads");
        if dl.is_dir() {
            return format!("~/Downloads/{base}.{ext}");
        }
    }
    std::env::temp_dir()
        .join(format!("{base}.{ext}"))
        .to_string_lossy()
        .into_owned()
}

fn expand_user_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(trimmed)
}

fn replace_path_extension(raw: &str, new_ext: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return format!("~/Downloads/query_result.{new_ext}");
    }
    let prefix_tilde = trimmed.starts_with("~/");
    let body = trimmed.strip_prefix("~/").unwrap_or(trimmed);
    let mut pb = PathBuf::from(body);
    pb.set_extension(new_ext);
    if prefix_tilde {
        format!("~/{}", pb.display())
    } else {
        pb.display().to_string()
    }
}

/// Export Data dialog supporting all 15 built-in extractors (`CSV`, `SQL-Insert-Statements`,
/// `SQL-Insert-Multirow`, `JSON`, `Markdown`, `Excel .xlsx`, etc.) with live preview (`P5-02`).
pub fn open_export_dialog(
    store: Arc<ChunkedColumnStore>,
    table_name: String,
    dialect: DialectId,
    window: &mut Window,
    cx: &mut App,
) {
    let initial_table = if table_name.trim().is_empty() {
        "query_result".to_string()
    } else {
        table_name
    };
    let table_input = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("target_table")
            .default_value(initial_table.clone())
    });
    let path_input = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("~/Downloads/export.csv")
            .default_value(default_export_path(
                &initial_table,
                ExtractorFormat::Csv.extension(),
            ))
    });
    let selected_fmt = Rc::new(std::cell::Cell::new(ExtractorFormat::Csv));
    let status_msg = Rc::new(std::cell::RefCell::new(None::<(bool, String)>));
    let preview_rows: Vec<usize> = (0..store.row_count().min(12)).collect();

    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let is_dark = theme.mode.is_dark();
        let ink = brutal_ink(is_dark);
        let tint = brutal_tint(is_dark);
        let mono = theme.mono_font_family.clone();
        let fmt = selected_fmt.get();
        let active_table = {
            let v = table_input.read(cx).value().trim().to_string();
            if v.is_empty() {
                "target_table".to_string()
            } else {
                v
            }
        };
        let preview = extract_text(
            &store,
            &preview_rows,
            fmt,
            &active_table,
            dialect,
            &CsvOptions::default(),
        );
        let st_copy = store.clone();
        let st_file = store.clone();
        let tbl_copy_in = table_input.clone();
        let tbl_file_in = table_input.clone();
        let p_in = path_input.clone();
        let status_copy = status_msg.clone();
        let status_file = status_msg.clone();
        let status_now = status_msg.borrow().clone();

        dialog
            .title(format!(
                "Export Data — {} row(s) ({})",
                store.row_count(),
                dialect.display_name()
            ))
            .width(px(720.0))
            .child(
                v_flex()
                    .gap_2p5()
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(theme.foreground)
                                    .child("Extractor Format"),
                            )
                            .child(
                                h_flex().gap_1().flex_wrap().children(
                                    ExtractorFormat::ALL.iter().copied().enumerate().map(
                                        |(ix, f)| {
                                            let sf = selected_fmt.clone();
                                            let p_fmt = path_input.clone();
                                            let st_clr = status_msg.clone();
                                            let active = f == fmt;
                                            Button::new(SharedString::from(format!("exf-{ix}")))
                                                .xsmall()
                                                .when(active, |b| {
                                                    b.primary()
                                                        .border_2()
                                                        .border_color(ink)
                                                        .shadow(brutal_shadow(is_dark, 2.0))
                                                })
                                                .when(!active, |b| {
                                                    b.outline().border_1().border_color(ink)
                                                })
                                                .label(f.label())
                                                .on_click(move |_, w, cx| {
                                                    sf.set(f);
                                                    *st_clr.borrow_mut() = None;
                                                    let cur = p_fmt.read(cx).value().to_string();
                                                    let updated =
                                                        replace_path_extension(&cur, f.extension());
                                                    p_fmt.update(cx, |s, cx| {
                                                        s.set_value(updated, w, cx);
                                                    });
                                                    w.refresh();
                                                })
                                        },
                                    ),
                                ),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .w(px(230.0))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child("Table"),
                                    )
                                    .child(div().flex_1().child(Input::new(&table_input).xsmall())),
                            )
                            .child(
                                h_flex()
                                    .flex_1()
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child("Output File"),
                                    )
                                    .child(div().flex_1().child(Input::new(&path_input).xsmall())),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(div().text_xs().text_color(theme.muted_foreground).child(
                                format!(
                                    "Preview (first {} row(s) as {}):",
                                    preview_rows.len(),
                                    fmt.label()
                                ),
                            ))
                            .child(
                                div()
                                    .p_2p5()
                                    .max_h(px(230.0))
                                    .overflow_hidden()
                                    .rounded(px(4.0))
                                    .bg(theme.muted)
                                    .border_1()
                                    .border_color(ink)
                                    .font_family(mono)
                                    .text_xs()
                                    .text_color(theme.foreground)
                                    .child(preview),
                            ),
                    )
                    .when_some(status_now, |d, (ok, msg)| {
                        d.child(
                            div()
                                .px_2p5()
                                .py_1p5()
                                .rounded(px(4.0))
                                .border_1()
                                .border_color(if ok { ink } else { theme.danger })
                                .bg(tint)
                                .text_xs()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(if ok { theme.foreground } else { theme.danger })
                                .child(msg),
                        )
                    }),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_between()
                    .gap_1p5()
                    .child(
                        Button::new("exp-close")
                            .ghost()
                            .xsmall()
                            .label("Close")
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(
                                Button::new("exp-copy")
                                    .outline()
                                    .xsmall()
                                    .border_1()
                                    .border_color(ink)
                                    .icon(Icon::empty().path("icons/copy.svg"))
                                    .label("Copy to Clipboard")
                                    .on_click(move |_, w, cx| {
                                        let tbl = tbl_copy_in.read(cx).value().trim().to_string();
                                        let txt = extract_text(
                                            &st_copy,
                                            &[],
                                            fmt,
                                            &tbl,
                                            dialect,
                                            &CsvOptions::default(),
                                        );
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(txt));
                                        *status_copy.borrow_mut() = Some((
                                            true,
                                            format!(
                                                "Copied {} row(s) as {} to clipboard.",
                                                st_copy.row_count(),
                                                fmt.label()
                                            ),
                                        ));
                                        w.refresh();
                                    }),
                            )
                            .child(
                                Button::new("exp-save")
                                    .primary()
                                    .xsmall()
                                    .border_2()
                                    .border_color(ink)
                                    .shadow(brutal_shadow(is_dark, 2.0))
                                    .label("Export to File")
                                    .on_click(move |_, w, cx| {
                                        let raw_p = p_in.read(cx).value().trim().to_string();
                                        let tbl = tbl_file_in.read(cx).value().trim().to_string();
                                        if raw_p.is_empty() {
                                            *status_file.borrow_mut() = Some((
                                                false,
                                                "Please enter an output file path.".to_string(),
                                            ));
                                            w.refresh();
                                            return;
                                        }
                                        let target = expand_user_path(&raw_p);
                                        if let Some(parent) = target.parent()
                                            && !parent.as_os_str().is_empty()
                                        {
                                            let _ = std::fs::create_dir_all(parent);
                                        }
                                        match export_to_file(
                                            &st_file,
                                            &[],
                                            fmt,
                                            &tbl,
                                            dialect,
                                            &CsvOptions::default(),
                                            Path::new(&target),
                                        ) {
                                            Ok(()) => {
                                                *status_file.borrow_mut() = Some((
                                                    true,
                                                    format!(
                                                        "Exported {} row(s) ({}) → {}",
                                                        st_file.row_count(),
                                                        fmt.label(),
                                                        raw_p
                                                    ),
                                                ));
                                            }
                                            Err(err) => {
                                                *status_file.borrow_mut() =
                                                    Some((false, format!("Export failed: {err}")));
                                            }
                                        }
                                        w.refresh();
                                    }),
                            ),
                    ),
            )
    });
}

/// Visual Modify Table dialog (`Cmd+F6`, `P5-09`) with live DDL preview (incl. SQLite rebuild).
pub fn open_modify_table_dialog(
    dialect: DialectId,
    schema: Option<String>,
    table: String,
    columns: Vec<CachedColumn>,
    on_execute: RunScriptCb,
    on_open_console: RunScriptCb,
    window: &mut Window,
    cx: &mut App,
) {
    let col_name_in = cx.new(|cx| InputState::new(window, cx).placeholder("new_column_name"));
    let col_type_in = cx.new(|cx| InputState::new(window, cx).default_value("TEXT"));
    let staged = Rc::new(std::cell::RefCell::new(Vec::<TableModification>::new()));

    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();
        let plan = plan_alter_table(
            dialect,
            schema.as_deref(),
            &table,
            &columns,
            &staged.borrow(),
        );
        let script = if plan.is_empty() {
            "-- Add a column or stage a modification above to preview DDL.".to_string()
        } else {
            plan.join("\n")
        };
        let s_add = staged.clone();
        let s_rev = staged.clone();
        let n_in = col_name_in.clone();
        let t_in = col_type_in.clone();
        let exec_script = script.clone();
        let con_script = script.clone();
        let on_exec = on_execute.clone();
        let on_con = on_open_console.clone();

        dialog
            .title(format!(
                "Modify Table: {table} ({})",
                dialect.display_name()
            ))
            .width(px(620.0))
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(div().flex_1().child(Input::new(&col_name_in).xsmall()))
                            .child(div().w(px(140.0)).child(Input::new(&col_type_in).xsmall()))
                            .child(
                                Button::new("mt-add-col")
                                    .outline()
                                    .xsmall()
                                    .label("+ Add Column")
                                    .on_click(move |_, w, cx| {
                                        let name = n_in.read(cx).value().trim().to_string();
                                        let ty = t_in.read(cx).value().trim().to_string();
                                        if !name.is_empty() && !ty.is_empty() {
                                            s_add.borrow_mut().push(TableModification::AddColumn {
                                                name,
                                                data_type: ty,
                                                nullable: true,
                                                default_expr: None,
                                            });
                                            w.refresh();
                                        }
                                    }),
                            )
                            .child(
                                Button::new("mt-revert")
                                    .ghost()
                                    .xsmall()
                                    .label("Revert")
                                    .on_click(move |_, w, _cx| {
                                        s_rev.borrow_mut().clear();
                                        w.refresh();
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .p_2()
                            .max_h(px(180.0))
                            .overflow_hidden()
                            .rounded_md()
                            .bg(theme.muted)
                            .border_1()
                            .border_color(theme.border)
                            .font_family(mono)
                            .text_xs()
                            .child(script),
                    ),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_1p5()
                    .child(
                        Button::new("mt-con")
                            .outline()
                            .xsmall()
                            .label("Open in Console")
                            .on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                on_con(con_script.clone(), w, cx);
                            }),
                    )
                    .child(
                        Button::new("mt-exec")
                            .primary()
                            .xsmall()
                            .label("Execute DDL")
                            .on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                on_exec(exec_script.clone(), w, cx);
                            }),
                    ),
            )
    });
}

/// Visual Modify Grants / Privileges matrix dialog (`P5-10`).
pub fn open_grants_dialog(
    dialect: DialectId,
    schema: Option<String>,
    table: String,
    on_open_console: RunScriptCb,
    window: &mut Window,
    cx: &mut App,
) {
    let role_in = cx.new(|cx| InputState::new(window, cx).default_value("app_readonly"));
    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let role = role_in.read(cx).value().trim().to_string();
        let grant_sql = plan_grant_statement(
            dialect,
            schema.as_deref(),
            &table,
            if role.is_empty() { "role_name" } else { &role },
            &["SELECT", "INSERT", "UPDATE"],
            false,
        );
        let con_sql = grant_sql.clone();
        let cb = on_open_console.clone();
        dialog
            .title(format!("Modify Grants — {table}"))
            .width(px(520.0))
            .child(
                v_flex().gap_2().child(Input::new(&role_in).xsmall()).child(
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(theme.muted)
                        .border_1()
                        .border_color(theme.border)
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .child(grant_sql),
                ),
            )
            .footer(
                h_flex().w_full().justify_end().child(
                    Button::new("gr-open")
                        .primary()
                        .xsmall()
                        .label("Open GRANT in Console")
                        .on_click(move |_, w, cx| {
                            w.close_dialog(cx);
                            cb(con_sql.clone(), w, cx);
                        }),
                ),
            )
    });
}

/// Structural Schema Diff Viewer dialog (`P5-12`) with 2-way migration scripts.
pub fn open_schema_diff_dialog(
    entries: Vec<SchemaDiffEntry>,
    on_open_migration: RunScriptCb,
    window: &mut Window,
    cx: &mut App,
) {
    let l2r = build_migration_script(&entries, true);
    let r2l = build_migration_script(&entries, false);
    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let cb_l = on_open_migration.clone();
        let cb_r = on_open_migration.clone();
        let l_script = l2r.clone();
        let r_script = r2l.clone();

        dialog
            .title(format!("Schema Diff ({} object(s))", entries.len()))
            .width(px(640.0))
            .child(
                v_flex()
                    .max_h(px(300.0))
                    .overflow_hidden()
                    .gap_1()
                    .children(entries.iter().take(40).map(|e| {
                        let color = match e.status {
                            DiffStatus::Added => theme.success,
                            DiffStatus::Removed => theme.danger,
                            DiffStatus::Modified => theme.warning,
                            DiffStatus::Identical => theme.muted_foreground,
                        };
                        h_flex()
                            .px_2()
                            .py_1()
                            .rounded_sm()
                            .border_1()
                            .border_color(theme.border)
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(color)
                                    .child(format!("{:?}", e.status)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_xs()
                                    .child(e.object_name.clone()),
                            )
                    }))
                    .when(entries.is_empty(), |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child("Schemas are identical."),
                        )
                    }),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_1p5()
                    .child(
                        Button::new("sd-r2l")
                            .outline()
                            .xsmall()
                            .label("Migrate Right → Left")
                            .on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                cb_r(r_script.clone(), w, cx);
                            }),
                    )
                    .child(
                        Button::new("sd-l2r")
                            .primary()
                            .xsmall()
                            .label("Migrate Left → Right")
                            .on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                cb_l(l_script.clone(), w, cx);
                            }),
                    ),
            )
    });
}
