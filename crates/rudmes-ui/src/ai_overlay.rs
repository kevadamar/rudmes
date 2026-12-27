//! Opt-in Inline Ghost-Text Completion & AI SQL Prompt Dialog (`P4-16`–`P4-18`).
//!
//! Lightweight UI layer with **0 MB RAM overhead and 0 subprocesses** when disabled.
//! Actual network/LSP calls live in `rudmes-ai` (enabled via `--features ai` on
//! `rudmes-app`) and enforce schema-only privacy guards.

use gpui::{
    App, AppContext as _, ParentElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use std::cell::RefCell;
use std::rc::Rc;

/// Active ghost-text suggestion state bound to a SQL console (`P4-16`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GhostTextState {
    pub suggestion: Option<String>,
    pub provider_label: &'static str,
}

impl GhostTextState {
    /// Sets a new inline completion suggestion.
    pub fn show(&mut self, text: impl Into<String>, provider: &'static str) {
        let s = text.into();
        self.suggestion = (!s.is_empty()).then_some(s);
        self.provider_label = provider;
    }

    /// Consumes the full suggestion (`Tab`).
    pub fn accept_all(&mut self) -> Option<String> {
        self.suggestion.take()
    }

    /// Consumes the next word (`Cmd+Right`) and keeps the remainder.
    pub fn accept_next_word(&mut self) -> Option<String> {
        let current = self.suggestion.take()?;
        let trimmed_start = current.len() - current.trim_start().len();
        let rest = &current[trimmed_start..];
        let word_end = rest
            .find(|c: char| c.is_whitespace())
            .map_or(rest.len(), |idx| idx);
        let split_at = trimmed_start + word_end;
        let accepted = current[..split_at].to_string();
        let remaining = current[split_at..].to_string();
        if !remaining.is_empty() {
            self.suggestion = Some(remaining);
        }
        (!accepted.is_empty()).then_some(accepted)
    }

    /// Dismisses the active suggestion (`Esc`).
    pub fn dismiss(&mut self) {
        self.suggestion = None;
    }
}

/// Callback invoked when the user submits a schema-only prompt from `Cmd+I`.
pub type AiPromptSubmitCb = Rc<dyn Fn(String, String, &mut Window, &mut App)>;
/// Callback invoked when the user clicks "Configure AI / Copilot…" from the prompt modal.
pub type OpenAiSettingsCb = Rc<dyn Fn(&mut Window, &mut App)>;

/// Opens the opt-in **Inline AI SQL Prompt (`Cmd+I`)** dialog with schema-only privacy notice.
pub fn open_ai_prompt_dialog(
    schema_ddl_preview: String,
    ai_enabled: bool,
    provider_summary: String,
    on_submit: AiPromptSubmitCb,
    on_open_settings: Option<OpenAiSettingsCb>,
    window: &mut Window,
    cx: &mut App,
) {
    let prompt_in = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("Describe SQL to generate, explain, optimize, or fix…")
    });
    let mode_state = Rc::new(RefCell::new("Generate"));

    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let mode = *mode_state.borrow();
        let cb = on_submit.clone();
        let open_cfg = on_open_settings.clone();
        let ddl = schema_ddl_preview.clone();
        let summary = provider_summary.clone();
        let modes = ["Generate", "Explain", "Optimize", "Fix"];

        dialog
            .title("Inline AI SQL Prompt (⌘I)")
            .width(px(560.0))
            .child(
                v_flex()
                    .gap_2p5()
                    .child(
                        div()
                            .p_2()
                            .rounded_sm()
                            .bg(theme.muted)
                            .border_1()
                            .border_color(theme.border)
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(if ai_enabled {
                                format!(
                                    "Active: {summary} • Privacy Guard: Schema-only mode (DDL only — zero table rows sent)."
                                )
                            } else {
                                "AI & Copilot is disabled by default (0 MB idle overhead). Open Settings → AI & Copilot to enable Ollama, BYOK (OpenAI/Anthropic/Gemini), or GitHub Copilot LSP."
                                    .to_string()
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .children(modes.into_iter().enumerate().map(|(ix, m)| {
                                let ms = mode_state.clone();
                                let active = m == mode;
                                Button::new(("ai-mode", ix))
                                    .when(active, |b| b.primary())
                                    .when(!active, |b| b.outline())
                                    .xsmall()
                                    .label(m)
                                    .on_click(move |_, window, _| {
                                        *ms.borrow_mut() = m;
                                        window.refresh();
                                    })
                            })),
                    )
                    .child(Input::new(&prompt_in).xsmall())
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("DDL context attached: {} chars", ddl.len())),
                    )
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("ai-open-settings")
                                    .outline()
                                    .xsmall()
                                    .label("AI / Copilot Settings…")
                                    .on_click(move |_, window, cx| {
                                        window.close_dialog(cx);
                                        if let Some(cfg_cb) = &open_cfg {
                                            cfg_cb(window, cx);
                                        }
                                    }),
                            )
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .child(
                                        Button::new("ai-cancel")
                                            .ghost()
                                            .xsmall()
                                            .label("Cancel")
                                            .on_click(|_, window, cx| window.close_dialog(cx)),
                                    )
                                    .child(
                                        Button::new("ai-submit")
                                            .primary()
                                            .xsmall()
                                            .label("Run Prompt")
                                            .disabled(!ai_enabled)
                                            .on_click({
                                                let prompt_for_btn = prompt_in.clone();
                                                let mode_for_btn = mode_state.clone();
                                                move |_, window, cx| {
                                                    let text =
                                                        prompt_for_btn.read(cx).value().to_string();
                                                    let m = (*mode_for_btn.borrow()).to_string();
                                                    window.close_dialog(cx);
                                                    cb(m, text, window, cx);
                                                }
                                            }),
                                    ),
                            ),
                    ),
            )
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ghost_text_supports_word_and_full_accept() {
        let mut g = GhostTextState::default();
        g.show("SELECT id, email FROM users", "BYOK");
        assert_eq!(g.accept_next_word().as_deref(), Some("SELECT"));
        assert_eq!(g.accept_next_word().as_deref(), Some(" id,"));
        assert_eq!(g.accept_all().as_deref(), Some(" email FROM users"));
        assert!(g.suggestion.is_none());
        g.show("LIMIT 50", "Copilot");
        g.dismiss();
        assert!(g.suggestion.is_none());
    }
}
