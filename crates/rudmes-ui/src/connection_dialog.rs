//! Data Sources & Drivers Dialog (`P1-14`) with General, SSH/SSL, and Options tabs.

use crate::theme::{hex_to_hsla, tabular_nums};
use gpui::{
    App, AppContext as _, Entity, ParentElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use parking_lot::RwLock;
use rudmes_core::{
    DataSourceConfig, DataSourceId, DialectId, EnvironmentTag, IntrospectionLevel, SecretString,
    SshAuthKind, SshConfig, TlsMode,
};
use rudmes_storage::DataSourceScope;
use std::sync::Arc;

/// Payload returned when the user clicks Save inside the Connection Dialog.
#[derive(Debug, Clone)]
pub struct SaveDataSourceRequest {
    pub scope: DataSourceScope,
    pub config: DataSourceConfig,
    /// Only `Some` if user typed a new password (saved exclusively in OS Keychain).
    pub password: Option<SecretString>,
    /// Only `Some` if user typed an SSH password or passphrase (saved in OS Keychain).
    pub ssh_secret: Option<SecretString>,
}

/// Outcome returned by the async `Test Connection` callback.
#[derive(Debug, Clone)]
pub struct ConnectionTestResult {
    pub ok: bool,
    pub summary: String,
    pub remediation: Option<String>,
}

pub type ParseUrlCb =
    Arc<dyn Fn(&str) -> Result<(DataSourceConfig, Option<SecretString>), String> + Send + Sync>;
pub type TestConnCb = Arc<
    dyn Fn(
            DataSourceConfig,
            Option<SecretString>,
            Option<SecretString>,
            Arc<RwLock<Option<ConnectionTestResult>>>,
            &mut Window,
            &mut App,
        ) + Send
        + Sync,
>;
pub type SaveConnCb = std::rc::Rc<dyn Fn(SaveDataSourceRequest, &mut Window, &mut App)>;

/// Callbacks injected into the Connection Dialog from [`crate::WorkspaceShell`].
#[derive(Clone)]
pub struct ConnectionDialogCallbacks {
    pub parse_url: ParseUrlCb,
    pub on_test: TestConnCb,
    pub on_save: SaveConnCb,
}

impl std::fmt::Debug for ConnectionDialogCallbacks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionDialogCallbacks")
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DialogTab {
    General,
    SshSsl,
    Options,
}

struct DialogDraft {
    id: DataSourceId,
    existing_secret_key_id: Option<String>,
    existing_ssh_secret_key_id: Option<String>,
    tab: DialogTab,
    dialect: DialectId,
    env_tag: EnvironmentTag,
    tls_mode: TlsMode,
    ssh_enabled: bool,
    ssh_auth_password: bool,
    read_only: bool,
    auto_commit: bool,
    disable_literal_history: bool,
    introspection_level: IntrospectionLevel,
    scope: DataSourceScope,
}

/// Opens the Data Sources & Drivers modal dialog (new or editing existing).
pub fn open_connection_dialog(
    existing: Option<(DataSourceScope, DataSourceConfig)>,
    callbacks: ConnectionDialogCallbacks,
    window: &mut Window,
    cx: &mut App,
) {
    let (init_scope, init_cfg) = existing.unwrap_or_else(|| {
        (
            DataSourceScope::Global,
            DataSourceConfig::new("Local PostgreSQL", DialectId::PostgreSql),
        )
    });

    let url_in = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("Paste URL: postgres://user:pass@host:5432/db or jdbc:...")
    });
    let name_in = cx.new(|cx| InputState::new(window, cx).default_value(init_cfg.name.clone()));
    let folder_in = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("Optional group (e.g. Work/Payments)")
            .default_value(init_cfg.folder.clone().unwrap_or_default())
    });
    let host_in = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("127.0.0.1")
            .default_value(init_cfg.host.clone().unwrap_or_default())
    });
    let port_in = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("5432")
            .default_value(init_cfg.port.map(|p| p.to_string()).unwrap_or_default())
    });
    let db_in = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("Database or file path")
            .default_value(
                init_cfg
                    .file_path
                    .clone()
                    .or_else(|| init_cfg.database.clone())
                    .unwrap_or_default(),
            )
    });
    let user_in = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("username")
            .default_value(init_cfg.username.clone().unwrap_or_default())
    });
    let pass_in = cx.new(|cx| {
        InputState::new(window, cx)
            .masked(true)
            .placeholder(if init_cfg.secret_key_id.is_some() {
                "Stored in OS Keychain (leave blank to keep)"
            } else {
                "Password (stored in OS Keychain)"
            })
    });
    let ca_in = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("/path/to/ca.pem (optional)")
            .default_value(init_cfg.tls_ca_cert_path.clone().unwrap_or_default())
    });

    let init_ssh = init_cfg.ssh.clone();
    let ssh_host_in = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("bastion.example.com")
            .default_value(
                init_ssh
                    .as_ref()
                    .map(|s| s.host.clone())
                    .unwrap_or_default(),
            )
    });
    let ssh_port_in = cx.new(|cx| {
        InputState::new(window, cx).placeholder("22").default_value(
            init_ssh
                .as_ref()
                .map(|s| s.port.to_string())
                .unwrap_or_else(|| "22".to_string()),
        )
    });
    let ssh_user_in = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("ssh user")
            .default_value(
                init_ssh
                    .as_ref()
                    .map(|s| s.username.clone())
                    .unwrap_or_default(),
            )
    });
    let ssh_key_in = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("~/.ssh/id_ed25519")
            .default_value(
                init_ssh
                    .as_ref()
                    .and_then(|s| match &s.auth {
                        SshAuthKind::PrivateKey { key_path } => Some(key_path.clone()),
                        _ => None,
                    })
                    .unwrap_or_default(),
            )
    });
    let ssh_jump_in = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("ProxyJump (optional)")
            .default_value(
                init_ssh
                    .as_ref()
                    .and_then(|s| s.proxy_jump.clone())
                    .unwrap_or_default(),
            )
    });
    let ssh_secret_in = cx.new(|cx| {
        InputState::new(window, cx)
            .masked(true)
            .placeholder("SSH password / key passphrase (Keychain)")
    });
    let idle_in = cx.new(|cx| {
        InputState::new(window, cx).default_value(init_cfg.idle_timeout_secs.to_string())
    });
    let query_timeout_in = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("Auto (45s PROD / 60s, 0 = Off)")
            .default_value(
                init_cfg
                    .query_timeout_secs
                    .map(|s| s.to_string())
                    .unwrap_or_default(),
            )
    });

    let draft = Arc::new(RwLock::new(DialogDraft {
        id: init_cfg.id,
        existing_secret_key_id: init_cfg.secret_key_id,
        existing_ssh_secret_key_id: init_ssh.and_then(|s| s.secret_key_id),
        tab: DialogTab::General,
        dialect: init_cfg.dialect,
        env_tag: init_cfg.env_tag,
        tls_mode: init_cfg.tls_mode,
        ssh_enabled: init_cfg.ssh.as_ref().is_some_and(|s| s.enabled),
        ssh_auth_password: matches!(
            init_cfg.ssh.as_ref().map(|s| &s.auth),
            Some(SshAuthKind::Password)
        ),
        read_only: init_cfg.read_only,
        auto_commit: init_cfg.auto_commit,
        disable_literal_history: init_cfg.disable_literal_history,
        introspection_level: init_cfg.introspection_level,
        scope: init_scope,
    }));

    let test_status: Arc<RwLock<Option<ConnectionTestResult>>> = Arc::new(RwLock::new(None));

    let fields = DialogFields {
        url_in,
        name_in,
        folder_in,
        host_in,
        port_in,
        db_in,
        user_in,
        pass_in,
        ca_in,
        ssh_host_in,
        ssh_port_in,
        ssh_user_in,
        ssh_key_in,
        ssh_jump_in,
        ssh_secret_in,
        idle_in,
        query_timeout_in,
    };

    window.open_dialog(cx, move |dialog, _window, cx| {
        let state = draft.read().clone();
        let theme = cx.theme().clone();
        let is_dark = theme.mode.is_dark();

        let tab_bar = h_flex()
            .gap_1()
            .border_b_1()
            .border_color(theme.border)
            .pb_2()
            .child(tab_btn("dlg-tab-gen", "General", state.tab == DialogTab::General, draft.clone(), DialogTab::General))
            .child(tab_btn("dlg-tab-ssh", "SSH / SSL", state.tab == DialogTab::SshSsl, draft.clone(), DialogTab::SshSsl))
            .child(tab_btn("dlg-tab-opt", "Options", state.tab == DialogTab::Options, draft.clone(), DialogTab::Options));

        let body = match state.tab {
            DialogTab::General => {
                let d_for_parse = draft.clone();
                let f_for_parse = fields.clone();
                let parse_cb = callbacks.parse_url.clone();
                let ts_parse = test_status.clone();
                let is_embedded = matches!(state.dialect, DialectId::Sqlite);

                v_flex()
                    .gap_2p5()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(div().flex_1().child(Input::new(&fields.url_in).xsmall()))
                            .child(
                                Button::new("dlg-parse-url")
                                    .outline()
                                    .xsmall()
                                    .label("Parse URL")
                                    .tooltip("Populate fields from postgres://, mysql://, sqlite://, or jdbc: URL")
                                    .on_click(move |_, window, cx| {
                                        let raw = f_for_parse.url_in.read(cx).value().to_string();
                                        match parse_cb(&raw) {
                                            Ok((cfg, pw)) => {
                                                {
                                                    let mut d = d_for_parse.write();
                                                    d.dialect = cfg.dialect;
                                                    d.tls_mode = cfg.tls_mode;
                                                }
                                                f_for_parse.name_in.update(cx, |s, cx| s.set_value(cfg.name, window, cx));
                                                if let Some(h) = cfg.host {
                                                    f_for_parse.host_in.update(cx, |s, cx| s.set_value(h, window, cx));
                                                }
                                                if let Some(p) = cfg.port {
                                                    f_for_parse.port_in.update(cx, |s, cx| s.set_value(p.to_string(), window, cx));
                                                }
                                                let db_or_file = cfg.file_path.or(cfg.database).unwrap_or_default();
                                                f_for_parse.db_in.update(cx, |s, cx| s.set_value(db_or_file, window, cx));
                                                if let Some(u) = cfg.username {
                                                    f_for_parse.user_in.update(cx, |s, cx| s.set_value(u, window, cx));
                                                }
                                                if let Some(secret) = pw {
                                                    f_for_parse.pass_in.update(cx, |s, cx| s.set_value(secret.expose().to_string(), window, cx));
                                                }
                                                if let Some(ca) = cfg.tls_ca_cert_path {
                                                    f_for_parse.ca_in.update(cx, |s, cx| s.set_value(ca, window, cx));
                                                }
                                                *ts_parse.write() = Some(ConnectionTestResult {
                                                    ok: true,
                                                    summary: "URL parsed cleanly (password will be saved to OS Keychain).".into(),
                                                    remediation: None,
                                                });
                                            }
                                            Err(err) => {
                                                *ts_parse.write() = Some(ConnectionTestResult {
                                                    ok: false,
                                                    summary: err,
                                                    remediation: None,
                                                });
                                            }
                                        }
                                        window.refresh();
                                    }),
                            ),
                    )
                    .child(field_row(
                        "Dialect",
                        h_flex()
                            .gap_1()
                            .flex_wrap()
                            .children([
                                (DialectId::PostgreSql, "PostgreSQL"),
                                (DialectId::MySql, "MySQL"),
                                (DialectId::MariaDb, "MariaDB"),
                                (DialectId::Sqlite, "SQLite"),
                            ].into_iter().map(|(dia, lbl)| {
                                let d = draft.clone();
                                let f_port = fields.port_in.clone();
                                let is_sel = state.dialect == dia;
                                Button::new(lbl)
                                    .xsmall()
                                    .when(is_sel, |b| b.primary())
                                    .when(!is_sel, |b| b.outline())
                                    .label(lbl)
                                    .on_click(move |_, window, cx| {
                                        d.write().dialect = dia;
                                        if let Some(port) = dia.default_port() {
                                            f_port.update(cx, |s, cx| s.set_value(port.to_string(), window, cx));
                                        }
                                        window.refresh();
                                    })
                            })),
                        &theme,
                    ))
                    .child(field_row("Name", Input::new(&fields.name_in).xsmall(), &theme))
                    .child(field_row("Folder", Input::new(&fields.folder_in).xsmall(), &theme))
                    .when(!is_embedded, |this| {
                        this.child(field_row(
                            "Host / Port",
                            h_flex()
                                .gap_1p5()
                                .child(div().flex_1().child(Input::new(&fields.host_in).xsmall()))
                                .child(div().w(px(90.0)).child(Input::new(&fields.port_in).xsmall().font_features(tabular_nums()))),
                            &theme,
                        ))
                    })
                    .child(field_row(
                        if is_embedded { "File Path" } else { "Database" },
                        Input::new(&fields.db_in).xsmall(),
                        &theme,
                    ))
                    .when(!is_embedded, |this| {
                        this.child(field_row("User", Input::new(&fields.user_in).xsmall(), &theme))
                            .child(field_row("Password", Input::new(&fields.pass_in).xsmall().mask_toggle(), &theme))
                    })
                    .child(field_row(
                        "Environment",
                        h_flex()
                            .gap_1()
                            .children([
                                EnvironmentTag::Local,
                                EnvironmentTag::Development,
                                EnvironmentTag::Staging,
                                EnvironmentTag::Production,
                            ].into_iter().map(|tag| {
                                let d = draft.clone();
                                let active = state.env_tag == tag;
                                let fg = hex_to_hsla(if is_dark { tag.dark_fg_hex() } else { tag.light_fg_hex() });
                                let bg = hex_to_hsla(if is_dark { tag.dark_bg_hex() } else { tag.light_bg_hex() });
                                let label = tag.label().to_string();
                                Button::new(label.clone())
                                    .xsmall()
                                    .outline()
                                    .when(active, |b| b.border_2().border_color(theme.link))
                                    .child(
                                        div()
                                            .px_1p5()
                                            .rounded_sm()
                                            .bg(bg)
                                            .text_color(fg)
                                            .text_size(px(10.0))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .child(label),
                                    )
                                    .on_click(move |_, window, _| {
                                        let mut w = d.write();
                                        if tag.is_production() {
                                            w.read_only = true;
                                            w.disable_literal_history = true;
                                        }
                                        w.env_tag = tag.clone();
                                        window.refresh();
                                    })
                            })),
                        &theme,
                    ))
            }
            DialogTab::SshSsl => v_flex()
                .gap_2p5()
                .child(field_row(
                    "TLS Mode",
                    h_flex()
                        .gap_1()
                        .flex_wrap()
                        .children([
                            (TlsMode::Disable, "disable"),
                            (TlsMode::Prefer, "prefer"),
                            (TlsMode::Require, "require"),
                            (TlsMode::VerifyCa, "verify-ca"),
                            (TlsMode::VerifyFull, "verify-full"),
                        ].into_iter().map(|(mode, lbl)| {
                            let d = draft.clone();
                            let is_sel = state.tls_mode == mode;
                            Button::new(lbl)
                                .xsmall()
                                .when(is_sel, |b| b.primary())
                                .when(!is_sel, |b| b.outline())
                                .label(lbl)
                                .on_click(move |_, window, _| {
                                    d.write().tls_mode = mode;
                                    window.refresh();
                                })
                        })),
                    &theme,
                ))
                .child(field_row("CA PEM", Input::new(&fields.ca_in).xsmall(), &theme))
                .child(
                    h_flex()
                        .pt_2()
                        .border_t_1()
                        .border_color(theme.border)
                        .gap_2()
                        .items_center()
                        .child({
                            let d = draft.clone();
                            Button::new("dlg-ssh-toggle")
                                .xsmall()
                                .when(state.ssh_enabled, |b| b.primary())
                                .when(!state.ssh_enabled, |b| b.outline())
                                .label(if state.ssh_enabled { "SSH Tunnel: ON" } else { "SSH Tunnel: OFF" })
                                .on_click(move |_, window, _| {
                                    let mut w = d.write();
                                    w.ssh_enabled = !w.ssh_enabled;
                                    window.refresh();
                                })
                        })
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child("Verifies ~/.ssh/known_hosts (anti-MITM)"),
                        ),
                )
                .when(state.ssh_enabled, |this| {
                    this.child(field_row(
                        "SSH Host / Port",
                        h_flex()
                            .gap_1p5()
                            .child(div().flex_1().child(Input::new(&fields.ssh_host_in).xsmall()))
                            .child(div().w(px(80.0)).child(Input::new(&fields.ssh_port_in).xsmall())),
                        &theme,
                    ))
                    .child(field_row("SSH User", Input::new(&fields.ssh_user_in).xsmall(), &theme))
                    .child(field_row(
                        "Auth Mode",
                        h_flex()
                            .gap_1()
                            .child({
                                let d = draft.clone();
                                Button::new("ssh-auth-key")
                                    .xsmall()
                                    .when(!state.ssh_auth_password, |b| b.primary())
                                    .when(state.ssh_auth_password, |b| b.outline())
                                    .label("Key / Agent")
                                    .on_click(move |_, window, _| {
                                        d.write().ssh_auth_password = false;
                                        window.refresh();
                                    })
                            })
                            .child({
                                let d = draft.clone();
                                Button::new("ssh-auth-pw")
                                    .xsmall()
                                    .when(state.ssh_auth_password, |b| b.primary())
                                    .when(!state.ssh_auth_password, |b| b.outline())
                                    .label("Password")
                                    .on_click(move |_, window, _| {
                                        d.write().ssh_auth_password = true;
                                        window.refresh();
                                    })
                            }),
                        &theme,
                    ))
                    .child(field_row("Identity Key", Input::new(&fields.ssh_key_in).xsmall(), &theme))
                    .child(field_row("ProxyJump", Input::new(&fields.ssh_jump_in).xsmall(), &theme))
                    .child(field_row("SSH Secret", Input::new(&fields.ssh_secret_in).xsmall().mask_toggle(), &theme))
                }),
            DialogTab::Options => v_flex()
                .gap_2p5()
                .child(toggle_row("dlg-ro", "Read-Only Guard", "Blocks mutating SQL client-side and sets read-only session", state.read_only, &theme, {
                    let d = draft.clone();
                    move |window| {
                        let mut w = d.write();
                        w.read_only = !w.read_only;
                        window.refresh();
                    }
                }))
                .child(toggle_row("dlg-tx", "Auto-Commit", "Disable for manual Commit / Rollback transactions", state.auto_commit, &theme, {
                    let d = draft.clone();
                    move |window| {
                        let mut w = d.write();
                        w.auto_commit = !w.auto_commit;
                        window.refresh();
                    }
                }))
                .child(toggle_row("dlg-hist", "Disable Literal History", "Recommended for Production environments", state.disable_literal_history, &theme, {
                    let d = draft.clone();
                    move |window| {
                        let mut w = d.write();
                        w.disable_literal_history = !w.disable_literal_history;
                        window.refresh();
                    }
                }))
                .child(field_row("Idle Timeout (s)", Input::new(&fields.idle_in).xsmall().font_features(tabular_nums()), &theme))
                .child(field_row("Query Timeout (s)", Input::new(&fields.query_timeout_in).xsmall().font_features(tabular_nums()), &theme))
                .child(field_row(
                    "Introspection",
                    h_flex()
                        .gap_1()
                        .children([
                            (IntrospectionLevel::Auto, "Auto"),
                            (IntrospectionLevel::Level1, "L1 Names"),
                            (IntrospectionLevel::Level2, "L2 Schema"),
                            (IntrospectionLevel::Level3, "L3 Full DDL"),
                        ].into_iter().map(|(lvl, lbl)| {
                            let d = draft.clone();
                            let is_sel = state.introspection_level == lvl;
                            Button::new(lbl)
                                .xsmall()
                                .when(is_sel, |b| b.primary())
                                .when(!is_sel, |b| b.outline())
                                .label(lbl)
                                .on_click(move |_, window, _| {
                                    d.write().introspection_level = lvl;
                                    window.refresh();
                                })
                        })),
                    &theme,
                ))
                .child(field_row(
                    "Storage Scope",
                    h_flex()
                        .gap_1()
                        .child({
                            let d = draft.clone();
                            let is_global = state.scope == DataSourceScope::Global;
                            Button::new("scope-global")
                                .xsmall()
                                .when(is_global, |b| b.primary())
                                .when(!is_global, |b| b.outline())
                                .label("Global (~/.local/share/rudmes)")
                                .on_click(move |_, window, _| {
                                    d.write().scope = DataSourceScope::Global;
                                    window.refresh();
                                })
                        })
                        .child({
                            let d = draft.clone();
                            let is_ws = state.scope == DataSourceScope::Workspace;
                            Button::new("scope-ws")
                                .xsmall()
                                .when(is_ws, |b| b.primary())
                                .when(!is_ws, |b| b.outline())
                                .label("Workspace (.rudmes/)")
                                .on_click(move |_, window, _| {
                                    d.write().scope = DataSourceScope::Workspace;
                                    window.refresh();
                                })
                        }),
                    &theme,
                )),
        };

        let status_banner = test_status.read().clone().map(|res| {
            let color = if res.ok { theme.success } else { theme.danger };
            h_flex()
                .mt_2()
                .px_2p5()
                .py_1p5()
                .rounded_md()
                .border_1()
                .border_color(color)
                .gap_2()
                .items_center()
                .child(
                    Icon::empty()
                        .path(if res.ok { "icons/circle-check.svg" } else { "icons/circle-x.svg" })
                        .xsmall()
                        .text_color(color),
                )
                .child(div().text_xs().text_color(color).child(res.summary))
        });

        let d_test = draft.clone();
        let f_test = fields.clone();
        let on_test = callbacks.on_test.clone();
        let ts_test = test_status.clone();

        let d_save = draft.clone();
        let f_save = fields.clone();
        let on_save = callbacks.on_save.clone();

        dialog
            .title("Data Sources & Drivers")
            .width(px(620.0))
            .overlay_closable(false)
            .child(
                v_flex()
                    .gap_3()
                    .child(tab_bar)
                    .child(body)
                    .when_some(status_banner, |this, b| this.child(b)),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_between()
                    .child(
                        Button::new("dlg-test")
                            .outline()
                            .xsmall()
                            .label("Test Connection")
                            .tooltip("Verify connectivity, latency, and TLS without saving")
                            .on_click(move |_, window, cx| {
                                let req = build_request(&d_test, &f_test, cx);
                                *ts_test.write() = Some(ConnectionTestResult {
                                    ok: true,
                                    summary: "Testing connection…".into(),
                                    remediation: None,
                                });
                                on_test(
                                    req.config,
                                    req.password,
                                    req.ssh_secret,
                                    ts_test.clone(),
                                    window,
                                    cx,
                                );
                                window.refresh();
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("dlg-cancel")
                                    .ghost()
                                    .xsmall()
                                    .label("Cancel")
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                            .child(
                                Button::new("dlg-save")
                                    .primary()
                                    .xsmall()
                                    .label("Save")
                                    .on_click(move |_, window, cx| {
                                        let req = build_request(&d_save, &f_save, cx);
                                        on_save(req, window, cx);
                                        window.close_dialog(cx);
                                    }),
                            ),
                    ),
            )
    });
}

#[derive(Clone)]
struct DialogFields {
    url_in: Entity<InputState>,
    name_in: Entity<InputState>,
    folder_in: Entity<InputState>,
    host_in: Entity<InputState>,
    port_in: Entity<InputState>,
    db_in: Entity<InputState>,
    user_in: Entity<InputState>,
    pass_in: Entity<InputState>,
    ca_in: Entity<InputState>,
    ssh_host_in: Entity<InputState>,
    ssh_port_in: Entity<InputState>,
    ssh_user_in: Entity<InputState>,
    ssh_key_in: Entity<InputState>,
    ssh_jump_in: Entity<InputState>,
    ssh_secret_in: Entity<InputState>,
    idle_in: Entity<InputState>,
    query_timeout_in: Entity<InputState>,
}

fn build_request(
    draft: &Arc<RwLock<DialogDraft>>,
    f: &DialogFields,
    cx: &App,
) -> SaveDataSourceRequest {
    let d = draft.read().clone();
    let name_raw = f.name_in.read(cx).value().to_string();
    let name = if name_raw.trim().is_empty() {
        d.dialect.display_name().to_string()
    } else {
        name_raw.trim().to_string()
    };
    let folder = non_empty(&f.folder_in.read(cx).value());
    let host = non_empty(&f.host_in.read(cx).value());
    let port = f
        .port_in
        .read(cx)
        .value()
        .trim()
        .parse::<u16>()
        .ok()
        .or_else(|| d.dialect.default_port());
    let db_or_file = non_empty(&f.db_in.read(cx).value());
    let username = non_empty(&f.user_in.read(cx).value());
    let password = non_empty(&f.pass_in.read(cx).value()).map(SecretString::new);
    let ca_path = non_empty(&f.ca_in.read(cx).value());
    let idle_secs = f
        .idle_in
        .read(cx)
        .value()
        .trim()
        .parse::<u64>()
        .unwrap_or(900);
    let query_timeout_secs = {
        let raw = f.query_timeout_in.read(cx).value();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            trimmed.parse::<u64>().ok()
        }
    };

    let ssh = if d.ssh_enabled {
        let key_path = f.ssh_key_in.read(cx).value().trim().to_string();
        let auth = if d.ssh_auth_password {
            SshAuthKind::Password
        } else if !key_path.is_empty() {
            SshAuthKind::PrivateKey { key_path }
        } else {
            SshAuthKind::Agent
        };
        Some(SshConfig {
            enabled: true,
            host: f.ssh_host_in.read(cx).value().trim().to_string(),
            port: f
                .ssh_port_in
                .read(cx)
                .value()
                .trim()
                .parse::<u16>()
                .unwrap_or(22),
            username: f.ssh_user_in.read(cx).value().trim().to_string(),
            auth,
            proxy_jump: non_empty(&f.ssh_jump_in.read(cx).value()),
            secret_key_id: d.existing_ssh_secret_key_id,
            keepalive_secs: 30,
        })
    } else {
        None
    };

    let ssh_secret = non_empty(&f.ssh_secret_in.read(cx).value()).map(SecretString::new);
    let is_embedded = matches!(d.dialect, DialectId::Sqlite | DialectId::DuckDb);

    let config = DataSourceConfig {
        id: d.id,
        name,
        dialect: d.dialect,
        folder,
        host: if is_embedded { None } else { host },
        port: if is_embedded { None } else { port },
        database: if is_embedded {
            None
        } else {
            db_or_file.clone()
        },
        file_path: if is_embedded { db_or_file } else { None },
        username,
        secret_key_id: d.existing_secret_key_id,
        tls_mode: if is_embedded {
            TlsMode::Disable
        } else {
            d.tls_mode
        },
        tls_ca_cert_path: ca_path,
        ssh,
        env_tag: d.env_tag,
        read_only: d.read_only,
        auto_commit: d.auto_commit,
        idle_timeout_secs: idle_secs,
        query_timeout_secs,
        disable_literal_history: d.disable_literal_history,
        introspection_level: d.introspection_level,
        startup_script: None,
    };

    SaveDataSourceRequest {
        scope: d.scope,
        config,
        password,
        ssh_secret,
    }
}

fn non_empty(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

fn tab_btn(
    id: &'static str,
    label: &'static str,
    active: bool,
    draft: Arc<RwLock<DialogDraft>>,
    target: DialogTab,
) -> Button {
    Button::new(id)
        .xsmall()
        .when(active, |b| b.primary())
        .when(!active, |b| b.ghost())
        .label(label)
        .on_click(move |_, window, _| {
            draft.write().tab = target;
            window.refresh();
        })
}

fn field_row(
    label: &'static str,
    control: impl gpui::IntoElement,
    theme: &gpui_component::theme::Theme,
) -> impl gpui::IntoElement {
    h_flex()
        .items_center()
        .gap_3()
        .child(
            div()
                .w(px(110.0))
                .flex_shrink_0()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(label),
        )
        .child(div().flex_1().child(control))
}

fn toggle_row(
    id: &'static str,
    title: &'static str,
    desc: &'static str,
    active: bool,
    theme: &gpui_component::theme::Theme,
    on_toggle: impl Fn(&mut Window) + 'static,
) -> impl gpui::IntoElement {
    h_flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            v_flex()
                .gap_0p5()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child(title),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(desc),
                ),
        )
        .child(
            Button::new(id)
                .xsmall()
                .when(active, |b| b.primary())
                .when(!active, |b| b.outline())
                .label(if active { "ON" } else { "OFF" })
                .on_click(move |_, window, _| on_toggle(window)),
        )
}

impl Clone for DialogDraft {
    fn clone(&self) -> Self {
        Self {
            id: self.id,
            existing_secret_key_id: self.existing_secret_key_id.clone(),
            existing_ssh_secret_key_id: self.existing_ssh_secret_key_id.clone(),
            tab: self.tab,
            dialect: self.dialect,
            env_tag: self.env_tag.clone(),
            tls_mode: self.tls_mode,
            ssh_enabled: self.ssh_enabled,
            ssh_auth_password: self.ssh_auth_password,
            read_only: self.read_only,
            auto_commit: self.auto_commit,
            disable_literal_history: self.disable_literal_history,
            introspection_level: self.introspection_level,
            scope: self.scope,
        }
    }
}
