//! DataGrip-style **"Dump to .sql"** modal dialog (`Built-in Pure-Rust Streaming`
//! and `Native CLI: mysqldump / pg_dump / sqlite3`) with live progress & Stop button.

use crate::theme::{brutal_ink, brutal_shadow, brutal_tint, hex_to_hsla, tabular_nums};
use gpui::{
    App, AppContext as _, ClipboardItem, Context, Entity, FocusHandle, Focusable, IntoElement,
    ParentElement, Render, SharedString, Styled, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use rudmes_core::{DataSourceConfig, DataSourceId, EnvironmentTag, ObjectKind};
use rudmes_io::{
    DumpContentMode, DumpEngine, DumpProgress, SqlDumpOptions, cli_tool_name, detect_cli_binary,
    prepare_dump_command_with_options,
};
use rudmes_storage::CatalogStore;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

pub type StartDumpCb = Rc<
    dyn Fn(
        DataSourceConfig,
        SqlDumpOptions,
        Box<dyn FnMut(DumpProgress, &mut App) + 'static>,
        &mut App,
    ),
>;
pub type CancelDumpCb = Rc<dyn Fn(DataSourceId, &mut App)>;
pub type OpenSqlFileCb = Rc<dyn Fn(PathBuf, DataSourceConfig, &mut Window, &mut App)>;

struct DumpSqlView {
    focus_handle: FocusHandle,
    config: DataSourceConfig,
    engine: DumpEngine,
    detected_cli: Option<PathBuf>,
    cli_name: Option<&'static str>,
    schema_in: Entity<InputState>,
    output_in: Entity<InputState>,
    cli_path_in: Entity<InputState>,
    row_cap_in: Entity<InputState>,
    available_tables: Vec<String>,
    selected_tables: HashSet<String>,
    mode: DumpContentMode,
    single_transaction: bool,
    drop_table_if_exists: bool,
    multi_row_insert: bool,
    disable_fk_checks: bool,
    include_views: bool,
    include_routines: bool,
    running: bool,
    progress: Option<DumpProgress>,
    on_start: Option<StartDumpCb>,
    on_cancel: Option<CancelDumpCb>,
    on_open_sql: Option<OpenSqlFileCb>,
}

impl std::fmt::Debug for DumpSqlView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DumpSqlView")
            .field("ds", &self.config.name)
            .field("engine", &self.engine)
            .field("running", &self.running)
            .finish_non_exhaustive()
    }
}

impl Focusable for DumpSqlView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl DumpSqlView {
    #[allow(clippy::too_many_arguments)]
    fn new(
        config: DataSourceConfig,
        initial_schema: Option<String>,
        initial_tables: Vec<String>,
        catalog: Option<CatalogStore>,
        on_start: Option<StartDumpCb>,
        on_cancel: Option<CancelDumpCb>,
        on_open_sql: Option<OpenSqlFileCb>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let cli_name = cli_tool_name(config.dialect);
        let detected_cli = cli_name.and_then(detect_cli_binary);
        let resolved_schema = initial_schema
            .filter(|s| !s.trim().is_empty())
            .or_else(|| config.database.clone())
            .or_else(|| {
                catalog.as_ref().and_then(|cat| {
                    cat.list_visible_schemas(config.id, Some(1))
                        .ok()
                        .and_then(|v| v.into_iter().next().map(|s| s.schema_name))
                })
            })
            .unwrap_or_else(|| match config.dialect {
                rudmes_core::DialectId::Sqlite => "main".to_string(),
                rudmes_core::DialectId::PostgreSql => "public".to_string(),
                _ => String::new(),
            });

        let available_tables: Vec<String> = catalog
            .as_ref()
            .and_then(|cat| {
                let sc_filter = (!resolved_schema.is_empty()).then_some(resolved_schema.as_str());
                cat.list_objects(config.id, sc_filter, None, 500).ok()
            })
            .map(|objs| {
                objs.into_iter()
                    .filter(|o| matches!(o.kind, ObjectKind::Table))
                    .map(|o| o.name)
                    .collect()
            })
            .unwrap_or_default();

        let selected_tables: HashSet<String> = initial_tables.into_iter().collect();

        let stem = if selected_tables.len() == 1 {
            selected_tables
                .iter()
                .next()
                .cloned()
                .unwrap_or_else(|| "dump".to_string())
        } else if !resolved_schema.is_empty() {
            resolved_schema.clone()
        } else {
            config.name.clone()
        };
        let default_path = default_dump_path(&stem);

        let schema_in = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("schema / database name")
                .default_value(resolved_schema)
        });
        let output_in = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("~/Downloads/dump.sql")
                .default_value(default_path)
        });
        let cli_path_in = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(cli_name.unwrap_or("cli binary path"))
                .default_value(
                    detected_cli
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                )
        });
        let row_cap_in = cx.new(|cx| {
            InputState::new(window, cx).placeholder("All rows (optional cap, e.g. 5000)")
        });

        Self {
            focus_handle: cx.focus_handle(),
            config,
            engine: DumpEngine::BuiltInSql,
            detected_cli,
            cli_name,
            schema_in,
            output_in,
            cli_path_in,
            row_cap_in,
            available_tables,
            selected_tables,
            mode: DumpContentMode::StructureAndData,
            single_transaction: true,
            drop_table_if_exists: true,
            multi_row_insert: true,
            disable_fk_checks: true,
            include_views: true,
            include_routines: false,
            running: false,
            progress: None,
            on_start,
            on_cancel,
            on_open_sql,
        }
    }

    fn build_options(&self, cx: &App) -> SqlDumpOptions {
        let schema_raw = self.schema_in.read(cx).value().trim().to_string();
        let output_raw = self.output_in.read(cx).value().trim().to_string();
        let cli_raw = self.cli_path_in.read(cx).value().trim().to_string();
        let row_cap = self
            .row_cap_in
            .read(cx)
            .value()
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|&n| n > 0);
        let mut tables: Vec<String> = self.selected_tables.iter().cloned().collect();
        tables.sort();

        SqlDumpOptions {
            engine: self.engine,
            schema: (!schema_raw.is_empty()).then_some(schema_raw),
            tables,
            mode: self.mode,
            single_transaction: self.single_transaction,
            drop_table_if_exists: self.drop_table_if_exists,
            multi_row_insert: self.multi_row_insert,
            disable_fk_checks: self.disable_fk_checks,
            include_views: self.include_views,
            include_routines: self.include_routines,
            row_limit_per_table: row_cap,
            custom_cli_path: (!cli_raw.is_empty()).then_some(cli_raw),
            output_path: expand_user_path(&output_raw),
        }
    }

    fn start_dump(&mut self, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        let Some(on_start) = self.on_start.clone() else {
            return;
        };
        let opts = self.build_options(cx);
        if opts.output_path.as_os_str().is_empty() {
            self.progress = Some(DumpProgress {
                stage: "Validation error".into(),
                current_table: None,
                table_index: 0,
                total_tables: 0,
                rows_written: 0,
                bytes_written: 0,
                elapsed_ms: 0.0,
                done: true,
                cancelled: false,
                error: Some("Please specify an output .sql file path.".into()),
                output_path: opts.output_path,
            });
            cx.notify();
            return;
        }

        self.running = true;
        self.progress = Some(DumpProgress {
            stage: match opts.engine {
                DumpEngine::BuiltInSql => "Opening read-only snapshot session…".into(),
                DumpEngine::NativeCli => "Preparing safe native CLI command…".into(),
            },
            current_table: None,
            table_index: 0,
            total_tables: opts.tables.len(),
            rows_written: 0,
            bytes_written: 0,
            elapsed_ms: 0.0,
            done: false,
            cancelled: false,
            error: None,
            output_path: opts.output_path.clone(),
        });
        cx.notify();

        let weak = cx.weak_entity();
        on_start(
            self.config.clone(),
            opts,
            Box::new(move |prog, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if prog.done {
                        this.running = false;
                    }
                    this.progress = Some(prog);
                    cx.notify();
                });
            }),
            cx,
        );
    }

    fn stop_dump(&mut self, cx: &mut Context<Self>) {
        if let Some(cb) = self.on_cancel.clone() {
            cb(self.config.id, cx);
        }
    }

    fn is_running(&self) -> bool {
        self.running
    }

    fn completed_output_path(&self) -> Option<PathBuf> {
        self.progress
            .as_ref()
            .filter(|p| p.done && !p.cancelled && p.error.is_none())
            .map(|p| p.output_path.clone())
    }
}

impl Render for DumpSqlView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let is_dark = theme.mode.is_dark();
        let tint = brutal_tint(is_dark);
        let mono = theme.mono_font_family.clone();
        let is_prod = self.config.env_tag.is_production();
        let show_env_badge = !matches!(self.config.env_tag, EnvironmentTag::Local);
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

        let preview_text = if self.engine == DumpEngine::NativeCli {
            let opts = self.build_options(cx);
            let host = self.config.host.as_deref().unwrap_or("127.0.0.1");
            let port = self
                .config
                .port
                .or_else(|| self.config.dialect.default_port())
                .unwrap_or(0);
            match prepare_dump_command_with_options(&self.config, None, host, port, &opts) {
                Ok(cmd) => cmd.preview_line(),
                Err(e) => format!("Cannot preview CLI command: {e}"),
            }
        } else {
            let scope_desc = if self.selected_tables.is_empty() {
                "All tables in schema".to_string()
            } else {
                format!("{} selected table(s)", self.selected_tables.len())
            };
            format!(
                "Built-in Pure-Rust streaming dump • {} • {} • Zero table lock snapshot (0600 file)",
                self.mode.label(),
                scope_desc
            )
        };

        let table_count = self.available_tables.len();
        let sel_count = self.selected_tables.len();
        let running = self.running;

        v_flex()
            .w_full()
            .gap_2p5()
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(theme.foreground)
                            .child(format!(
                                "{} ({})",
                                self.config.name,
                                self.config.dialect.display_name()
                            )),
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
                    }),
            )
            .when(is_prod, |this| {
                this.child(
                    h_flex()
                        .px_2p5()
                        .py_1p5()
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(theme.warning)
                        .bg(theme.background)
                        .gap_1p5()
                        .items_center()
                        .child(
                            Icon::empty()
                                .path("icons/triangle-alert.svg")
                                .xsmall()
                                .text_color(theme.warning),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(theme.warning)
                                .child("Production server: uses isolated read-only consistent snapshot (0 table locks). Consider selecting specific tables or setting a Row Cap for large schemas."),
                        ),
                )
            })
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .w(px(92.0))
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("Dump Engine"),
                    )
                    .child({
                        let is_builtin = self.engine == DumpEngine::BuiltInSql;
                        Button::new("dump-eng-builtin")
                            .xsmall()
                            .when(is_builtin, |b| b.primary())
                            .when(!is_builtin, |b| b.outline())
                            .disabled(running)
                            .label("Built-in SQL (No CLI)")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.engine = DumpEngine::BuiltInSql;
                                cx.notify();
                            }))
                    })
                    .child({
                        let is_cli = self.engine == DumpEngine::NativeCli;
                        Button::new("dump-eng-cli")
                            .xsmall()
                            .when(is_cli, |b| b.primary())
                            .when(!is_cli, |b| b.outline())
                            .disabled(running || self.cli_name.is_none())
                            .label(match (self.cli_name, &self.detected_cli) {
                                (Some(name), Some(_)) => format!("Native CLI ({name} ✓)"),
                                (Some(name), None) => format!("Native CLI ({name} not found)"),
                                (None, _) => "Native CLI (n/a)".to_string(),
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.engine = DumpEngine::NativeCli;
                                cx.notify();
                            }))
                    }),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .w(px(92.0))
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("Mode"),
                    )
                    .children(
                        [
                            DumpContentMode::StructureAndData,
                            DumpContentMode::StructureOnly,
                            DumpContentMode::DataOnly,
                        ]
                        .into_iter()
                        .map(|m| {
                            let is_sel = self.mode == m;
                            Button::new(SharedString::from(format!("dump-mode-{m:?}")))
                                .xsmall()
                                .when(is_sel, |b| b.primary())
                                .when(!is_sel, |b| b.outline())
                                .disabled(running)
                                .label(m.label())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.mode = m;
                                    cx.notify();
                                }))
                        }),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        h_flex()
                            .w(px(250.0))
                            .gap_1p5()
                            .items_center()
                            .child(
                                div()
                                    .w(px(92.0))
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("Schema / DB"),
                            )
                            .child(div().flex_1().child(Input::new(&self.schema_in).xsmall())),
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
                                    .child("Row Cap"),
                            )
                            .child(div().flex_1().child(Input::new(&self.row_cap_in).xsmall())),
                    ),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .w(px(92.0))
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("Output .sql"),
                    )
                    .child(div().flex_1().child(Input::new(&self.output_in).xsmall())),
            )
            .when(self.engine == DumpEngine::NativeCli, |this| {
                this.child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(
                            div()
                                .w(px(92.0))
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child("CLI Path"),
                        )
                        .child(div().flex_1().child(Input::new(&self.cli_path_in).xsmall())),
                )
            })
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .child(option_toggle(
                        "opt-tx",
                        "No-Lock Snapshot",
                        self.single_transaction,
                        running,
                        cx.listener(|this, _, _, cx| {
                            this.single_transaction = !this.single_transaction;
                            cx.notify();
                        }),
                    ))
                    .child(option_toggle(
                        "opt-drop",
                        "DROP TABLE IF EXISTS",
                        self.drop_table_if_exists,
                        running,
                        cx.listener(|this, _, _, cx| {
                            this.drop_table_if_exists = !this.drop_table_if_exists;
                            cx.notify();
                        }),
                    ))
                    .child(option_toggle(
                        "opt-multi",
                        "Multi-Row INSERT",
                        self.multi_row_insert,
                        running,
                        cx.listener(|this, _, _, cx| {
                            this.multi_row_insert = !this.multi_row_insert;
                            cx.notify();
                        }),
                    ))
                    .child(option_toggle(
                        "opt-fk",
                        "Disable FK Checks",
                        self.disable_fk_checks,
                        running,
                        cx.listener(|this, _, _, cx| {
                            this.disable_fk_checks = !this.disable_fk_checks;
                            cx.notify();
                        }),
                    ))
                    .child(option_toggle(
                        "opt-views",
                        "Include Views",
                        self.include_views,
                        running,
                        cx.listener(|this, _, _, cx| {
                            this.include_views = !this.include_views;
                            cx.notify();
                        }),
                    ))
                    .when(self.engine == DumpEngine::NativeCli, |row| {
                        row.child(option_toggle(
                            "opt-routines",
                            "Routines & Triggers",
                            self.include_routines,
                            running,
                            cx.listener(|this, _, _, cx| {
                                this.include_routines = !this.include_routines;
                                cx.notify();
                            }),
                        ))
                    }),
            )
            .when(table_count > 0, |this| {
                let sample_tables: Vec<String> =
                    self.available_tables.iter().take(48).cloned().collect();
                let selected_snap = self.selected_tables.clone();
                this.child(
                    v_flex()
                        .gap_1()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(if sel_count == 0 {
                                            format!(
                                                "Tables Scope: All ({table_count} cached — click any to filter)"
                                            )
                                        } else {
                                            format!("Tables Scope: {sel_count} of {table_count} selected")
                                        }),
                                )
                                .child(
                                    Button::new("dump-tbl-all")
                                        .ghost()
                                        .xsmall()
                                        .disabled(running)
                                        .ml_auto()
                                        .label("All")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.selected_tables.clear();
                                            cx.notify();
                                        })),
                                )
                                .when(sel_count > 0, |r| {
                                    r.child(
                                        Button::new("dump-tbl-clear")
                                            .ghost()
                                            .xsmall()
                                            .disabled(running)
                                            .label("Clear Filter")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.selected_tables.clear();
                                                cx.notify();
                                            })),
                                    )
                                }),
                        )
                        .child(
                            h_flex()
                                .flex_wrap()
                                .max_h(px(96.0))
                                .overflow_hidden()
                                .gap_1()
                                .p_1p5()
                                .rounded(px(4.0))
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.background)
                                .children(sample_tables.into_iter().enumerate().map(|(ix, tbl)| {
                                    let is_sel = selected_snap.contains(&tbl);
                                    let t_click = tbl.clone();
                                    Button::new(SharedString::from(format!("dump-t-{ix}")))
                                        .xsmall()
                                        .when(is_sel, |b| b.primary())
                                        .when(!is_sel, |b| b.outline())
                                        .disabled(running)
                                        .label(tbl)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if !this.selected_tables.remove(&t_click) {
                                                this.selected_tables.insert(t_click.clone());
                                            }
                                            cx.notify();
                                        }))
                                })),
                        ),
                )
            })
            .child(
                div()
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.muted)
                    .font_family(mono.clone())
                    .text_size(px(10.5))
                    .text_color(theme.foreground)
                    .truncate()
                    .child(preview_text),
            )
            .when_some(self.progress.clone(), |this, prog| {
                let pct = if prog.done && prog.error.is_none() && !prog.cancelled {
                    1.0f32
                } else if prog.total_tables > 0 {
                    (prog.table_index as f32 / prog.total_tables as f32).clamp(0.05, 0.98)
                } else {
                    0.35
                };
                let accent = if prog.error.is_some() || prog.cancelled {
                    theme.danger
                } else if prog.done {
                    theme.success
                } else {
                    theme.link
                };
                let stats_line = format!(
                    "{} • {} • {:.1}s",
                    format_rows_count(prog.rows_written),
                    format_bytes(prog.bytes_written),
                    prog.elapsed_ms / 1000.0
                );
                let is_success = prog.done && !prog.cancelled && prog.error.is_none();
                let out_path_copy = prog.output_path.to_string_lossy().into_owned();
                let out_path_open = prog.output_path.clone();
                let cfg_open = self.config.clone();
                let on_open = self.on_open_sql.clone();

                this.child(
                    v_flex()
                        .p_2p5()
                        .gap_1p5()
                        .rounded(px(4.0))
                        .border_2()
                        .border_color(accent)
                        .bg(tint)
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .truncate()
                                        .child(prog.stage),
                                )
                                .child(
                                    div()
                                        .font_family(mono.clone())
                                        .font_features(tabular_nums())
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(stats_line),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(4.0))
                                .rounded_full()
                                .bg(theme.muted)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui::relative(pct))
                                        .rounded_full()
                                        .bg(accent),
                                ),
                        )
                        .when_some(prog.error, |d, err| {
                            d.child(
                                div()
                                    .text_xs()
                                    .font_family(mono.clone())
                                    .text_color(theme.danger)
                                    .child(err),
                            )
                        })
                        .when(is_success, |d| {
                            d.child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_size(px(10.5))
                                            .font_family(mono.clone())
                                            .text_color(theme.muted_foreground)
                                            .truncate()
                                            .child(out_path_copy.clone()),
                                    )
                                    .child(
                                        Button::new("dump-copy-path")
                                            .outline()
                                            .xsmall()
                                            .icon(Icon::empty().path("icons/copy.svg"))
                                            .label("Copy Path")
                                            .on_click(move |_, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    out_path_copy.clone(),
                                                ));
                                            }),
                                    )
                                    .when(on_open.is_some(), |r| {
                                        r.child(
                                            Button::new("dump-open-sql")
                                                .outline()
                                                .xsmall()
                                                .icon(
                                                    Icon::empty().path("icons/square-terminal.svg"),
                                                )
                                                .label("Open in Console")
                                                .on_click(move |_, w, cx| {
                                                    if let Some(cb) = &on_open {
                                                        w.close_dialog(cx);
                                                        cb(
                                                            out_path_open.clone(),
                                                            cfg_open.clone(),
                                                            w,
                                                            cx,
                                                        );
                                                    }
                                                }),
                                        )
                                    }),
                            )
                        }),
                )
            })
    }
}

fn option_toggle(
    id: &'static str,
    label: &'static str,
    selected: bool,
    disabled: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    Button::new(id)
        .xsmall()
        .when(selected, |b| b.primary())
        .when(!selected, |b| b.outline())
        .disabled(disabled)
        .label(if selected {
            format!("✓ {label}")
        } else {
            label.to_string()
        })
        .on_click(on_click)
}

fn default_dump_path(stem: &str) -> String {
    let clean: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let clean = clean.trim_matches('_');
    let name = if clean.is_empty() {
        "rudmes_dump"
    } else {
        clean
    };
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("~/Downloads/{name}_{ts}.sql")
}

fn expand_user_path(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(raw)
}

fn format_rows_count(rows: u64) -> String {
    if rows == 0 {
        "CLI stream".to_string()
    } else {
        format!("{rows} rows")
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// Opens the DataGrip-style **Dump to .sql** modal dialog.
#[allow(clippy::too_many_arguments)]
pub fn open_dump_sql_dialog(
    config: DataSourceConfig,
    initial_schema: Option<String>,
    initial_tables: Vec<String>,
    catalog: Option<CatalogStore>,
    on_start: Option<StartDumpCb>,
    on_cancel: Option<CancelDumpCb>,
    on_open_sql: Option<OpenSqlFileCb>,
    window: &mut Window,
    cx: &mut App,
) {
    let view = cx.new(|cx| {
        DumpSqlView::new(
            config,
            initial_schema,
            initial_tables,
            catalog,
            on_start,
            on_cancel,
            on_open_sql,
            window,
            cx,
        )
    });

    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme();
        let is_dark = theme.mode.is_dark();
        let ink = brutal_ink(is_dark);
        let is_running = view.read(cx).is_running();
        let has_done_file = view.read(cx).completed_output_path().is_some();
        let v_start = view.clone();
        let v_stop = view.clone();

        dialog
            .title("Dump Database / Schema to .sql")
            .width(px(660.0))
            .child(view.clone())
            .footer(
                h_flex()
                    .w_full()
                    .justify_between()
                    .gap_2()
                    .child(
                        Button::new("dump-close")
                            .ghost()
                            .xsmall()
                            .disabled(is_running)
                            .label("Close")
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .when(is_running, |row| {
                                row.child(
                                    Button::new("dump-stop")
                                        .danger()
                                        .xsmall()
                                        .border_2()
                                        .border_color(ink)
                                        .shadow(brutal_shadow(is_dark, 1.5))
                                        .icon(Icon::empty().path("icons/square.svg"))
                                        .label("Stop Dump")
                                        .on_click(move |_, _, cx| {
                                            v_stop.update(cx, |this, cx| {
                                                this.stop_dump(cx);
                                            });
                                        }),
                                )
                            })
                            .when(!is_running, |row| {
                                row.child(
                                    Button::new("dump-start")
                                        .primary()
                                        .xsmall()
                                        .border_2()
                                        .border_color(ink)
                                        .shadow(brutal_shadow(is_dark, 2.0))
                                        .icon(Icon::empty().path("icons/file-text.svg"))
                                        .label(if has_done_file {
                                            "Dump Again"
                                        } else {
                                            "Start Dump (.sql)"
                                        })
                                        .on_click(move |_, _, cx| {
                                            v_start.update(cx, |this, cx| {
                                                this.start_dump(cx);
                                            });
                                        }),
                                )
                            }),
                    ),
            )
    });
}
