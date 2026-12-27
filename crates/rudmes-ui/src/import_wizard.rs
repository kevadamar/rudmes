//! Multi-step Import Data Wizard (`P5-05`):
//! - Step 1: pick `.csv`/`.tsv`/`.json`/`.jsonl`/`.xls`/`.xlsx` path
//! - Step 2: preview delimiter, inferred SQL column types, target column mapping,
//!   mode (`Create New Table` / `Append` / `Truncate & Insert`), and malformed-row report
//! - Step 3: emit transactional DDL + batched `INSERT` statements

use crate::theme::tabular_nums;
use gpui::{
    App, AppContext as _, IntoElement as _, ParentElement as _, SharedString, Styled as _, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use rudmes_core::{DataSourceConfig, quote_ident};
use rudmes_io::{ImportDataset, build_batch_inserts, generate_create_table_ddl, read_import_file};
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

/// Import write mode selected inside the wizard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImportTargetMode {
    CreateNew,
    Append,
    TruncateThenInsert,
}

pub type ImportExecCb = Rc<dyn Fn(DataSourceConfig, Vec<String>, &mut Window, &mut App)>;

struct WizardState {
    step: u8,
    mode: ImportTargetMode,
    dataset: Option<ImportDataset>,
    enabled_cols: Vec<bool>,
    error: Option<String>,
}

/// Opens the multi-step Import Data Wizard bound to `target_ds` (`P5-05`).
pub fn open_import_wizard(
    target_ds: DataSourceConfig,
    on_execute: ImportExecCb,
    window: &mut Window,
    cx: &mut App,
) {
    let path_in = cx.new(|cx| {
        InputState::new(window, cx).placeholder("/path/to/import.csv (.tsv, .json, .jsonl, .xlsx)")
    });
    let table_in = cx.new(|cx| InputState::new(window, cx).default_value("imported_data"));
    let state = Rc::new(RefCell::new(WizardState {
        step: 1,
        mode: ImportTargetMode::CreateNew,
        dataset: None,
        enabled_cols: Vec::new(),
        error: None,
    }));

    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();
        let st = state.borrow();
        let step = st.step;
        let mode = st.mode;
        let err = st.error.clone();
        let ds_preview = st.dataset.clone();
        let enabled = st.enabled_cols.clone();
        drop(st);

        let body = match step {
            1 => v_flex()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("Step 1/3 — Select a local CSV, TSV, JSON, JSONL, or Excel (.xls/.xlsx) file:"),
                )
                .child(Input::new(&path_in).xsmall())
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().text_xs().text_color(theme.muted_foreground).child("Target table:"))
                        .child(div().flex_1().child(Input::new(&table_in).xsmall())),
                )
                .when_some(err, |d, msg| {
                    d.child(div().text_xs().text_color(theme.danger).child(msg))
                })
                .into_any_element(),
            2 => {
                let Some(dataset) = ds_preview.clone() else {
                    return dialog.title("Import Data Wizard").child("No dataset loaded");
                };
                let delim_txt = dataset
                    .detected_delimiter
                    .map(|c| {
                        if c == '\t' {
                            "TAB".to_string()
                        } else {
                            format!("'{c}'")
                        }
                    })
                    .unwrap_or_else(|| "Structured".to_string());
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!(
                                "Step 2/3 — {} rows • {} cols • Delimiter: {delim_txt} • Malformed rows: {}",
                                dataset.rows.len(),
                                dataset.columns.len(),
                                dataset.error_rows.len()
                            )),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(mode_btn("imp-m-new", "Create Table", mode == ImportTargetMode::CreateNew, state.clone(), ImportTargetMode::CreateNew))
                            .child(mode_btn("imp-m-app", "Append", mode == ImportTargetMode::Append, state.clone(), ImportTargetMode::Append))
                            .child(mode_btn("imp-m-trc", "Truncate & Insert", mode == ImportTargetMode::TruncateThenInsert, state.clone(), ImportTargetMode::TruncateThenInsert)),
                    )
                    .child(
                        v_flex()
                            .max_h(px(180.0))
                            .overflow_hidden()
                            .gap_1()
                            .p_2()
                            .rounded_md()
                            .bg(theme.muted)
                            .border_1()
                            .border_color(theme.border)
                            .font_family(mono.clone())
                            .font_features(tabular_nums())
                            .text_xs()
                            .children(dataset.columns.iter().enumerate().map(|(ix, col)| {
                                let is_on = enabled.get(ix).copied().unwrap_or(true);
                                let st_t = state.clone();
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        Button::new(SharedString::from(format!("imp-col-{ix}")))
                                            .xsmall()
                                            .ghost()
                                            .selected(is_on)
                                            .label(if is_on { "✓" } else { "○" })
                                            .on_click(move |_, w, _| {
                                                let mut g = st_t.borrow_mut();
                                                if let Some(flag) = g.enabled_cols.get_mut(ix) {
                                                    *flag = !*flag;
                                                }
                                                w.refresh();
                                            }),
                                    )
                                    .child(div().flex_1().child(col.name.clone()))
                                    .child(div().text_color(theme.primary).child(col.data_type.clone()))
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_family(mono)
                            .text_color(theme.muted_foreground)
                            .child(
                                dataset
                                    .rows
                                    .first()
                                    .map(|r| format!("Preview row 1: {}", r.join(" | ")))
                                    .unwrap_or_else(|| "No sample rows".into()),
                            ),
                    )
                    .into_any_element()
            }
            _ => {
                let stmts = build_import_statements(
                    &target_ds,
                    table_in.read(cx).value().trim(),
                    mode,
                    ds_preview.as_ref(),
                    &enabled,
                );
                v_flex()
                    .gap_2()
                    .child(div().text_xs().text_color(theme.muted_foreground).child(format!(
                        "Step 3/3 — Ready to execute {} statement(s) on '{}' ({})",
                        stmts.len(),
                        target_ds.name,
                        target_ds.dialect.display_name()
                    )))
                    .child(
                        div()
                            .p_2()
                            .max_h(px(220.0))
                            .overflow_hidden()
                            .rounded_md()
                            .bg(theme.muted)
                            .border_1()
                            .border_color(theme.border)
                            .font_family(mono)
                            .text_xs()
                            .child(stmts.iter().take(8).cloned().collect::<Vec<_>>().join("\n")),
                    )
                    .into_any_element()
            }
        };

        let st_next = state.clone();
        let st_back = state.clone();
        let p_in = path_in.clone();
        let t_in = table_in.clone();
        let ds_exec = target_ds.clone();
        let exec_cb = on_execute.clone();

        dialog
            .title(format!("Import Data Wizard — {}", target_ds.name))
            .width(px(620.0))
            .child(body)
            .footer(
                h_flex()
                    .w_full()
                    .justify_between()
                    .child(
                        Button::new("imp-cancel")
                            .ghost()
                            .xsmall()
                            .label("Cancel")
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .when(step > 1, |this| {
                                this.child(
                                    Button::new("imp-back")
                                        .outline()
                                        .xsmall()
                                        .label("Back")
                                        .on_click(move |_, w, _| {
                                            st_back.borrow_mut().step -= 1;
                                            w.refresh();
                                        }),
                                )
                            })
                            .child(if step < 3 {
                                Button::new("imp-next")
                                    .primary()
                                    .xsmall()
                                    .label(if step == 1 { "Inspect File →" } else { "Preview SQL →" })
                                    .on_click(move |_, w, cx| {
                                        let mut g = st_next.borrow_mut();
                                        if g.step == 1 {
                                            let raw_p = p_in.read(cx).value().trim().to_string();
                                            match read_import_file(Path::new(&raw_p), 50_000) {
                                                Ok(ds) => {
                                                    g.enabled_cols = vec![true; ds.columns.len()];
                                                    g.dataset = Some(ds);
                                                    g.error = None;
                                                    g.step = 2;
                                                }
                                                Err(e) => g.error = Some(e.to_string()),
                                            }
                                        } else {
                                            g.step = 3;
                                        }
                                        w.refresh();
                                    })
                                    .into_any_element()
                            } else {
                                Button::new("imp-run")
                                    .primary()
                                    .xsmall()
                                    .label("Execute Import")
                                    .on_click(move |_, w, cx| {
                                        let g = st_next.borrow();
                                        let stmts = build_import_statements(
                                            &ds_exec,
                                            t_in.read(cx).value().trim(),
                                            g.mode,
                                            g.dataset.as_ref(),
                                            &g.enabled_cols,
                                        );
                                        drop(g);
                                        w.close_dialog(cx);
                                        if !stmts.is_empty() {
                                            exec_cb(ds_exec.clone(), stmts, w, cx);
                                        }
                                    })
                                    .into_any_element()
                            }),
                    ),
            )
    });
}

fn mode_btn(
    id: &'static str,
    label: &'static str,
    selected: bool,
    state: Rc<RefCell<WizardState>>,
    mode: ImportTargetMode,
) -> Button {
    Button::new(id)
        .xsmall()
        .ghost()
        .selected(selected)
        .label(label)
        .on_click(move |_, w, _| {
            state.borrow_mut().mode = mode;
            w.refresh();
        })
}

fn build_import_statements(
    ds: &DataSourceConfig,
    raw_table: &str,
    mode: ImportTargetMode,
    dataset: Option<&ImportDataset>,
    enabled: &[bool],
) -> Vec<String> {
    let Some(data) = dataset else {
        return Vec::new();
    };
    let table = if raw_table.is_empty() {
        "imported_data"
    } else {
        raw_table
    };
    let active_indices: Vec<usize> = data
        .columns
        .iter()
        .enumerate()
        .filter_map(|(i, _)| enabled.get(i).copied().unwrap_or(true).then_some(i))
        .collect();
    let cols: Vec<_> = active_indices
        .iter()
        .filter_map(|&i| data.columns.get(i).cloned())
        .collect();
    let names: Vec<String> = cols.iter().map(|c| c.name.clone()).collect();
    let projected_rows: Vec<Vec<String>> = data
        .rows
        .iter()
        .map(|r| {
            active_indices
                .iter()
                .map(|&i| r.get(i).cloned().unwrap_or_default())
                .collect()
        })
        .collect();

    let mut stmts = Vec::new();
    match mode {
        ImportTargetMode::CreateNew => {
            stmts.push(generate_create_table_ddl(ds.dialect, table, &cols));
        }
        ImportTargetMode::TruncateThenInsert => {
            let qt = quote_ident(ds.dialect, table);
            if ds.dialect == rudmes_core::DialectId::Sqlite {
                stmts.push(format!("DELETE FROM {qt};"));
            } else {
                stmts.push(format!("TRUNCATE TABLE {qt};"));
            }
        }
        ImportTargetMode::Append => {}
    }
    stmts.extend(build_batch_inserts(
        ds.dialect,
        table,
        &names,
        &projected_rows,
        100,
    ));
    stmts
}
