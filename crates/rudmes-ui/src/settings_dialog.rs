//! Settings Dialog: Theme Presets & Custom Keybinding Overrides (`P7-05`).

use crate::actions::{
    SHORTCUT_AI_PROMPT, SHORTCUT_COLUMNS, SHORTCUT_COMMAND_PALETTE, SHORTCUT_COMMIT,
    SHORTCUT_EXECUTE, SHORTCUT_FORMAT, SHORTCUT_GOTO_OBJECT, SHORTCUT_HISTORY,
    SHORTCUT_NEW_CONNECTION, SHORTCUT_REFRESH, SHORTCUT_SCROLL_EDITOR,
};
use crate::theme::{ThemePreset, apply_theme_preset, tabular_nums};
use gpui::{App, ParentElement as _, Styled as _, Window, div, prelude::FluentBuilder as _};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Sizable as _, WindowExt as _, h_flex, v_flex};
use std::cell::Cell;
use std::rc::Rc;

/// Opens the Settings dialog with 6 WCAG AA Theme Presets and DataGrip keymap reference.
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
        let mono = theme.mono_font_family.clone();
        let active = selected.get();

        dialog.title("Settings — Appearance & Keymap").child(
            v_flex()
                .gap_3()
                .child(
                    v_flex()
                        .gap_1p5()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child("Theme Preset (all verified WCAG AA >= 4.5:1)"),
                        )
                        .child(h_flex().gap_1().flex_wrap().children(
                            ThemePreset::ALL.into_iter().map(|preset| {
                                let sel = selected.clone();
                                let is_active = preset == active;
                                Button::new(("theme-preset", preset as usize))
                                    .when(is_active, |b| b.primary())
                                    .when(!is_active, |b| b.outline())
                                    .xsmall()
                                    .label(preset.label())
                                    .on_click(move |_, window, cx| {
                                        sel.set(preset);
                                        apply_theme_preset(preset, Some(window), cx);
                                    })
                            }),
                        )),
                )
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child("DataGrip macOS Keymap Preset"),
                        )
                        .children(keymaps.into_iter().map(|(label, keys)| {
                            h_flex()
                                .justify_between()
                                .px_2()
                                .py_0p5()
                                .rounded_sm()
                                .bg(theme.muted)
                                .child(div().text_xs().text_color(theme.foreground).child(label))
                                .child(
                                    div()
                                        .font_family(mono.clone())
                                        .font_features(tabular_nums())
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(keys),
                                )
                        })),
                ),
        )
    });
}
