//! Settings Dialog: Neobrutalism & Classic Theme Presets + Keymap Reference.

use crate::actions::{
    SHORTCUT_AI_PROMPT, SHORTCUT_COLUMNS, SHORTCUT_COMMAND_PALETTE, SHORTCUT_COMMIT,
    SHORTCUT_EXECUTE, SHORTCUT_FORMAT, SHORTCUT_GOTO_OBJECT, SHORTCUT_HISTORY,
    SHORTCUT_NEW_CONNECTION, SHORTCUT_REFRESH, SHORTCUT_SCROLL_EDITOR,
};
use crate::theme::{
    ThemePreset, apply_theme_preset, brutal_ink, brutal_shadow, hex_to_hsla, tabular_nums,
};
use gpui::{App, ParentElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Sizable as _, WindowExt as _, h_flex, v_flex};
use std::cell::Cell;
use std::rc::Rc;

/// Opens the Settings dialog with 6 WCAG AA Theme Presets and keymap reference.
pub fn open_settings_dialog(current_preset: ThemePreset, window: &mut Window, cx: &mut App) {
    let selected = Rc::new(Cell::new(current_preset));
    let keymaps = [
        ("Command Palette", SHORTCUT_COMMAND_PALETTE),
        ("Go to Database Object", SHORTCUT_GOTO_OBJECT),
        ("Execute Statement", SHORTCUT_EXECUTE),
        ("Format SQL", SHORTCUT_FORMAT),
        ("Commit Changes", SHORTCUT_COMMIT),
        ("Columns List", SHORTCUT_COLUMNS),
        ("Query History", SHORTCUT_HISTORY),
        ("Refresh Catalog", SHORTCUT_REFRESH),
        ("Scroll From Editor", SHORTCUT_SCROLL_EDITOR),
        ("AI Inline Prompt", SHORTCUT_AI_PROMPT),
        ("New Connection", SHORTCUT_NEW_CONNECTION),
    ];

    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let is_dark = theme.mode.is_dark();
        let ink = brutal_ink(is_dark);
        let mono = theme.mono_font_family.clone();
        let active = selected.get();

        dialog.title("Settings — Appearance & Keymap").child(
            v_flex()
                .gap_4()
                .child(
                    v_flex()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(theme.foreground)
                                .child("Theme Preset (WCAG AA >= 4.5:1 verified)"),
                        )
                        .child(h_flex().gap_2().flex_wrap().children(
                            ThemePreset::ALL.into_iter().map(|preset| {
                                let sel = selected.clone();
                                let is_active = preset == active;
                                let pal = preset.palette();
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        Button::new(("theme-preset", preset as usize))
                                            .when(is_active, |b| {
                                                b.primary()
                                                    .border_2()
                                                    .border_color(ink)
                                                    .shadow(brutal_shadow(is_dark, 2.0))
                                            })
                                            .when(!is_active, |b| {
                                                b.outline().border_1().border_color(ink)
                                            })
                                            .xsmall()
                                            .label(preset.label())
                                            .on_click(move |_, window, cx| {
                                                sel.set(preset);
                                                apply_theme_preset(preset, Some(window), cx);
                                            }),
                                    )
                                    .child(
                                        div()
                                            .w(px(10.0))
                                            .h(px(10.0))
                                            .rounded(px(2.0))
                                            .border_1()
                                            .border_color(ink)
                                            .bg(hex_to_hsla(pal.accent)),
                                    )
                            }),
                        )),
                )
                .child(
                    v_flex()
                        .gap_1p5()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(theme.foreground)
                                .child("Keyboard Shortcuts (macOS)"),
                        )
                        .child(
                            v_flex()
                                .rounded(px(4.0))
                                .border_2()
                                .border_color(ink)
                                .bg(theme.sidebar)
                                .overflow_hidden()
                                .children(keymaps.into_iter().enumerate().map(
                                    |(ix, (label, keys))| {
                                        h_flex()
                                            .justify_between()
                                            .px_2p5()
                                            .py_1()
                                            .when(ix > 0, |d| d.border_t_1().border_color(ink))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::MEDIUM)
                                                    .text_color(theme.foreground)
                                                    .child(label),
                                            )
                                            .child(
                                                div()
                                                    .font_family(mono.clone())
                                                    .font_features(tabular_nums())
                                                    .text_xs()
                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                    .text_color(theme.foreground)
                                                    .child(keys),
                                            )
                                    },
                                )),
                        ),
                ),
        )
    });
}
