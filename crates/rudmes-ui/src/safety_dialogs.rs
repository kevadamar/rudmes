//! Security & data-safety confirmation modals:
//! - SSH host key TOFU fingerprint prompt (`P1-03`)
//! - Destructive operation guard (`DROP` / `TRUNCATE`)
//! - Graceful shutdown uncommitted-transaction dialog (`P2-17`)

use crate::theme::tabular_nums;
use gpui::{App, ParentElement as _, Styled as _, Window, div, px};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use std::rc::Rc;

/// Decision returned by the SSH TOFU modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TofuChoice {
    AcceptOnce,
    AcceptAndSave,
    Reject,
}

/// Decision returned by the Graceful Shutdown dialog (`Cmd+Q`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuitChoice {
    CommitAndQuit,
    RollbackAndQuit,
    Cancel,
}

/// Displays an interactive SHA-256 fingerprint prompt for an unknown SSH bastion.
pub fn open_ssh_tofu_dialog(
    host: String,
    port: u16,
    algorithm: String,
    fingerprint_sha256: String,
    on_choice: Rc<dyn Fn(TofuChoice)>,
    window: &mut Window,
    cx: &mut App,
) {
    let decided = Rc::new(std::cell::Cell::new(false));
    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let mono = theme.mono_font_family.clone();
        let c_once = on_choice.clone();
        let c_save = on_choice.clone();
        let c_rej = on_choice.clone();
        let d_once = decided.clone();
        let d_save = decided.clone();
        let d_rej = decided.clone();

        dialog
            .title("Verify SSH Host Key (TOFU)")
            .width(px(520.0))
            .overlay_closable(false)
            .child(
                v_flex()
                    .gap_2p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Icon::empty()
                                    .path("icons/triangle-alert.svg")
                                    .small()
                                    .text_color(theme.warning),
                            )
                            .child(div().text_xs().text_color(theme.foreground).child(format!(
                                "The authenticity of host '{host}:{port}' cannot be verified."
                            ))),
                    )
                    .child(
                        div()
                            .p_2p5()
                            .rounded_md()
                            .bg(theme.muted)
                            .border_1()
                            .border_color(theme.border)
                            .font_family(mono)
                            .font_features(tabular_nums())
                            .text_xs()
                            .text_color(theme.foreground)
                            .child(format!("{algorithm}\n{fingerprint_sha256}")),
                    )
                    .child(
                        div().text_xs().text_color(theme.muted_foreground).child(
                            "Verify this fingerprint with your administrator before trusting.",
                        ),
                    ),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("tofu-reject")
                            .outline()
                            .xsmall()
                            .label("Reject")
                            .on_click(move |_, window, cx| {
                                if !d_rej.replace(true) {
                                    c_rej(TofuChoice::Reject);
                                }
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("tofu-once")
                            .outline()
                            .xsmall()
                            .label("Accept Once")
                            .on_click(move |_, window, cx| {
                                if !d_once.replace(true) {
                                    c_once(TofuChoice::AcceptOnce);
                                }
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("tofu-save")
                            .primary()
                            .xsmall()
                            .label("Trust & Save to known_hosts")
                            .on_click(move |_, window, cx| {
                                if !d_save.replace(true) {
                                    c_save(TofuChoice::AcceptAndSave);
                                }
                                window.close_dialog(cx);
                            }),
                    ),
            )
    });
}

pub type DestructiveConfirmCb = Rc<dyn Fn(&mut Window, &mut App)>;
pub type QuitChoiceCb = Rc<dyn Fn(QuitChoice, &mut App)>;

/// Prompts before running destructive SQL (`DROP`, `TRUNCATE`, or unguarded `DELETE`).
pub fn open_destructive_confirm_dialog(
    action_label: String,
    target_desc: String,
    is_production: bool,
    on_confirm: DestructiveConfirmCb,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let confirm = on_confirm.clone();
        let accent = if is_production {
            theme.danger
        } else {
            theme.warning
        };

        dialog
            .title(if is_production {
                format!("Production Guard: {action_label}")
            } else {
                format!("Confirm {action_label}")
            })
            .width(px(460.0))
            .overlay_closable(false)
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .p_2p5()
                            .rounded_md()
                            .border_1()
                            .border_color(accent)
                            .gap_2()
                            .items_center()
                            .child(
                                Icon::empty()
                                    .path("icons/triangle-alert.svg")
                                    .small()
                                    .text_color(accent),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(accent)
                                    .child(target_desc.clone()),
                            ),
                    )
                    .child(
                        div().text_xs().text_color(theme.muted_foreground).child(
                            "This operation may permanently remove data and cannot be undone.",
                        ),
                    ),
            )
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("destr-cancel")
                            .ghost()
                            .xsmall()
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("destr-confirm")
                            .primary()
                            .xsmall()
                            .label(action_label.clone())
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                confirm(window, cx);
                            }),
                    ),
            )
    });
}

/// Graceful shutdown prompt (`Cmd+Q`) when manual transactions are uncommitted (`P2-17`).
pub fn open_quit_confirm_dialog(
    uncommitted_count: usize,
    on_choice: QuitChoiceCb,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let c_commit = on_choice.clone();
        let c_rb = on_choice.clone();
        let c_cancel = on_choice.clone();

        dialog
            .title("Uncommitted Transactions")
            .width(px(460.0))
            .overlay_closable(false)
            .child(div().text_xs().text_color(theme.foreground).child(format!(
                "There are {uncommitted_count} open session(s) with uncommitted manual \
                         transactions. Choose how to proceed before quitting."
            )))
            .footer(
                h_flex()
                    .w_full()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("quit-cancel")
                            .ghost()
                            .xsmall()
                            .label("Cancel Exit")
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                c_cancel(QuitChoice::Cancel, cx);
                            }),
                    )
                    .child(
                        Button::new("quit-rb")
                            .outline()
                            .xsmall()
                            .label("Rollback & Quit")
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                c_rb(QuitChoice::RollbackAndQuit, cx);
                            }),
                    )
                    .child(
                        Button::new("quit-commit")
                            .primary()
                            .xsmall()
                            .label("Commit & Quit")
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                c_commit(QuitChoice::CommitAndQuit, cx);
                            }),
                    ),
            )
    });
}
