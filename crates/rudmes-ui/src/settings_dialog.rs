//! Settings Dialog: Appearance & Zoom, Opt-In AI & GitHub Copilot (Keychain-backed),
//! and Keymap Reference (`⌘,`).

use crate::actions::{
    AiInlinePrompt, SHORTCUT_AI_PROMPT, SHORTCUT_COLUMNS, SHORTCUT_COMMAND_PALETTE,
    SHORTCUT_COMMIT, SHORTCUT_EXECUTE, SHORTCUT_FORMAT, SHORTCUT_GOTO_OBJECT, SHORTCUT_HISTORY,
    SHORTCUT_NEW_CONNECTION, SHORTCUT_REFRESH, SHORTCUT_SCROLL_EDITOR, SHORTCUT_SETTINGS,
    SHORTCUT_ZOOM_IN, SHORTCUT_ZOOM_OUT, SHORTCUT_ZOOM_RESET, ZoomIn, ZoomOut, ZoomReset,
};
use crate::theme::{
    ThemePreset, apply_theme_preset, brutal_ink, brutal_shadow, brutal_tint, current_zoom_scale,
    hex_to_hsla, tabular_nums,
};
use gpui::{
    App, AppContext as _, ClipboardItem, IntoElement as _, ParentElement as _, Styled as _, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputState};
use gpui_component::theme::ActiveTheme as _;
use gpui_component::{Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use parking_lot::RwLock;
use rudmes_core::SecretString;
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

/// Active tab displayed inside the Settings modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    Appearance,
    AiCopilot,
    Keymap,
}

/// Supported opt-in AI & Copilot backend choices (0 MB idle overhead when disabled).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AiBackendKind {
    #[default]
    Ollama,
    OpenAi,
    Anthropic,
    Gemini,
    CopilotLsp,
}

impl AiBackendKind {
    pub const ALL: [Self; 5] = [
        Self::Ollama,
        Self::OpenAi,
        Self::Anthropic,
        Self::Gemini,
        Self::CopilotLsp,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ollama => "Ollama (Local)",
            Self::OpenAi => "OpenAI",
            Self::Anthropic => "Anthropic",
            Self::Gemini => "Gemini",
            Self::CopilotLsp => "GitHub Copilot",
        }
    }

    #[must_use]
    pub const fn default_endpoint(self) -> &'static str {
        match self {
            Self::Ollama => "http://127.0.0.1:11434/api/generate",
            Self::OpenAi => "https://api.openai.com/v1/chat/completions",
            Self::Anthropic => "https://api.anthropic.com/v1/messages",
            Self::Gemini => {
                "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions"
            }
            Self::CopilotLsp => "",
        }
    }

    #[must_use]
    pub const fn default_model(self) -> &'static str {
        match self {
            Self::Ollama => "qwen2.5-coder:7b",
            Self::OpenAi => "gpt-4o-mini",
            Self::Anthropic => "claude-sonnet-4-20250514",
            Self::Gemini => "gemini-2.5-flash",
            Self::CopilotLsp => "copilot-inline",
        }
    }

    #[must_use]
    pub const fn needs_api_key(self) -> bool {
        matches!(self, Self::OpenAi | Self::Anthropic | Self::Gemini)
    }
}

/// Non-secret AI & Copilot preferences persisted in `StateStore` (`"ai_settings"`).
///
/// Secrets (API keys / tokens) are **never** serialized here — they live exclusively
/// in the OS Keychain via `rudmes-crypto`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiSettingsConfig {
    pub enabled: bool,
    pub backend: AiBackendKind,
    pub endpoint_url: String,
    pub model: String,
    pub inline_ghost_text: bool,
    pub copilot_binary: String,
    pub copilot_idle_mins: u64,
    pub allow_row_data: bool,
}

impl Default for AiSettingsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            backend: AiBackendKind::Ollama,
            endpoint_url: AiBackendKind::Ollama.default_endpoint().to_string(),
            model: AiBackendKind::Ollama.default_model().to_string(),
            inline_ghost_text: true,
            copilot_binary: "copilot-language-server".to_string(),
            copilot_idle_mins: 15,
            allow_row_data: false,
        }
    }
}

/// Payload passed when the user clicks **Save AI Settings**.
#[derive(Clone)]
pub struct AiSettingsSaveRequest {
    pub config: AiSettingsConfig,
    /// `Some(Some(secret))` stores/replaces the Keychain API key;
    /// `Some(None)` removes any stored key; `None` leaves the existing key intact.
    pub api_key_update: Option<Option<SecretString>>,
}

impl std::fmt::Debug for AiSettingsSaveRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiSettingsSaveRequest")
            .field("config", &self.config)
            .field("has_key_update", &self.api_key_update.is_some())
            .finish()
    }
}

pub type SaveAiSettingsCb = Rc<dyn Fn(AiSettingsSaveRequest, &mut Window, &mut App)>;

/// Device Flow verification details shown while authenticating with GitHub Copilot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopilotDeviceCodeInfo {
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in_secs: u64,
}

/// Live GitHub Copilot authentication state rendered inside Settings → AI & Copilot.
#[derive(Debug, Clone)]
pub struct CopilotAuthUiState {
    pub status_text: String,
    pub signed_in_user: Option<String>,
    pub device_flow: Option<CopilotDeviceCodeInfo>,
    pub busy: bool,
}

impl Default for CopilotAuthUiState {
    fn default() -> Self {
        Self {
            status_text: "Idle (0 MB) — click Check Status or Sign in with GitHub".to_string(),
            signed_in_user: None,
            device_flow: None,
            busy: false,
        }
    }
}

pub type CopilotCheckStatusHook =
    Arc<dyn Fn(String, Arc<RwLock<CopilotAuthUiState>>, &mut Window, &mut App) + Send + Sync>;
pub type CopilotSignInStartHook =
    Arc<dyn Fn(String, Arc<RwLock<CopilotAuthUiState>>, &mut Window, &mut App) + Send + Sync>;
pub type CopilotSignInConfirmHook = Arc<
    dyn Fn(String, String, Arc<RwLock<CopilotAuthUiState>>, &mut Window, &mut App) + Send + Sync,
>;
pub type CopilotSignOutHook =
    Arc<dyn Fn(Arc<RwLock<CopilotAuthUiState>>, &mut Window, &mut App) + Send + Sync>;

/// Interactive GitHub Copilot LSP OAuth Device Flow callbacks injected from `rudmes-app`.
#[derive(Clone, Default)]
pub struct CopilotAuthCallbacks {
    pub check_status: Option<CopilotCheckStatusHook>,
    pub sign_in_start: Option<CopilotSignInStartHook>,
    pub sign_in_confirm: Option<CopilotSignInConfirmHook>,
    pub sign_out: Option<CopilotSignOutHook>,
}

impl std::fmt::Debug for CopilotAuthCallbacks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CopilotAuthCallbacks")
            .field("configured", &self.sign_in_start.is_some())
            .finish()
    }
}

/// Opens the multi-tab Settings dialog (Appearance & Zoom, AI & Copilot, Keymap).
#[allow(clippy::too_many_arguments)]
pub fn open_settings_dialog(
    current_preset: ThemePreset,
    initial_tab: SettingsTab,
    initial_ai: AiSettingsConfig,
    has_saved_api_key: bool,
    ai_runtime_available: bool,
    copilot_auth: CopilotAuthCallbacks,
    on_save_ai: Option<SaveAiSettingsCb>,
    window: &mut Window,
    cx: &mut App,
) {
    let active_tab = Rc::new(Cell::new(initial_tab));
    let selected_preset = Rc::new(Cell::new(current_preset));
    let ai_state = Arc::new(RwLock::new(initial_ai.clone()));
    let copilot_ui = Arc::new(RwLock::new(CopilotAuthUiState::default()));
    let key_present = Rc::new(Cell::new(has_saved_api_key));
    let clear_key_flag = Rc::new(Cell::new(false));

    let endpoint_in = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("https://api.openai.com/v1/chat/completions")
            .default_value(initial_ai.endpoint_url.clone())
    });
    let model_in = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("qwen2.5-coder:7b / gpt-4o-mini / claude-sonnet-4-20250514")
            .default_value(initial_ai.model.clone())
    });
    let api_key_in = cx.new(|cx| {
        InputState::new(window, cx)
            .masked(true)
            .placeholder(if has_saved_api_key {
                "•••••••• (saved in OS Keychain — enter to replace)"
            } else {
                "API key / token (stored securely in OS Keychain)"
            })
    });
    let copilot_bin_in = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("copilot-language-server")
            .default_value(initial_ai.copilot_binary.clone())
    });
    let copilot_idle_in = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("15")
            .default_value(initial_ai.copilot_idle_mins.to_string())
    });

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
        ("Settings & Copilot", SHORTCUT_SETTINGS),
        ("Zoom In", SHORTCUT_ZOOM_IN),
        ("Zoom Out", SHORTCUT_ZOOM_OUT),
        ("Reset Zoom (100%)", SHORTCUT_ZOOM_RESET),
        ("New Connection", SHORTCUT_NEW_CONNECTION),
    ];

    window.open_dialog(cx, move |dialog, _window, cx| {
        let theme = cx.theme().clone();
        let is_dark = theme.mode.is_dark();
        let ink = brutal_ink(is_dark);
        let tint = brutal_tint(is_dark);
        let mono = theme.mono_font_family.clone();
        let tab = active_tab.get();
        let preset_now = selected_preset.get();
        let zoom_pct = (current_zoom_scale() * 100.0).round() as i32;
        let ai_cfg = ai_state.read().clone();

        let tab_strip = h_flex()
            .gap_1p5()
            .pb_2()
            .border_b_2()
            .border_color(ink)
            .children(
                [
                    (SettingsTab::Appearance, "Appearance & Zoom"),
                    (SettingsTab::AiCopilot, "AI & Copilot"),
                    (SettingsTab::Keymap, "Keymap"),
                ]
                .into_iter()
                .enumerate()
                .map(|(ix, (t, label))| {
                    let at = active_tab.clone();
                    let is_active = tab == t;
                    Button::new(("set-tab", ix))
                        .when(is_active, |b| {
                            b.primary()
                                .border_2()
                                .border_color(ink)
                                .shadow(brutal_shadow(is_dark, 2.0))
                        })
                        .when(!is_active, |b| b.outline().border_1().border_color(ink))
                        .xsmall()
                        .label(label)
                        .on_click(move |_, window, _| {
                            at.set(t);
                            window.refresh();
                        })
                }),
            );

        let body = match tab {
            SettingsTab::Appearance => v_flex()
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
                                let sel = selected_preset.clone();
                                let is_active = preset == preset_now;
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
                        .gap_2()
                        .p_3()
                        .rounded(px(4.0))
                        .border_2()
                        .border_color(ink)
                        .bg(theme.sidebar)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(theme.foreground)
                                .child("Interface & SQL Editor Zoom"),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Button::new("set-zoom-out")
                                        .outline()
                                        .xsmall()
                                        .border_1()
                                        .border_color(ink)
                                        .icon(Icon::empty().path("icons/zoom-out.svg"))
                                        .label("Zoom Out (⌘-)")
                                        .on_click(|_, window, cx| {
                                            window.dispatch_action(Box::new(ZoomOut), cx);
                                        }),
                                )
                                .child(
                                    div()
                                        .px_2p5()
                                        .py_1()
                                        .rounded(px(3.0))
                                        .border_1()
                                        .border_color(ink)
                                        .bg(tint)
                                        .font_family(mono.clone())
                                        .font_features(tabular_nums())
                                        .text_xs()
                                        .font_weight(gpui::FontWeight::BOLD)
                                        .text_color(theme.foreground)
                                        .child(format!("{zoom_pct}%")),
                                )
                                .child(
                                    Button::new("set-zoom-in")
                                        .outline()
                                        .xsmall()
                                        .border_1()
                                        .border_color(ink)
                                        .icon(Icon::empty().path("icons/zoom-in.svg"))
                                        .label("Zoom In (⌘+)")
                                        .on_click(|_, window, cx| {
                                            window.dispatch_action(Box::new(ZoomIn), cx);
                                        }),
                                )
                                .child(
                                    Button::new("set-zoom-reset")
                                        .ghost()
                                        .xsmall()
                                        .label("Reset (⌘0)")
                                        .on_click(|_, window, cx| {
                                            window.dispatch_action(Box::new(ZoomReset), cx);
                                        }),
                                ),
                        ),
                )
                .into_any_element(),

            SettingsTab::AiCopilot => {
                let st_enable = ai_state.clone();
                let st_ghost = ai_state.clone();
                let st_privacy = ai_state.clone();
                let st_save = ai_state.clone();
                let ep_save = endpoint_in.clone();
                let mod_save = model_in.clone();
                let key_save = api_key_in.clone();
                let cbin_save = copilot_bin_in.clone();
                let cidle_save = copilot_idle_in.clone();
                let clr_flag = clear_key_flag.clone();
                let clr_btn_flag = clear_key_flag.clone();
                let kp_btn = key_present.clone();
                let save_cb = on_save_ai.clone();

                let is_copilot = ai_cfg.backend == AiBackendKind::CopilotLsp;
                let has_key = key_present.get() && !clear_key_flag.get();

                v_flex()
                    .gap_3()
                    .child(
                        h_flex()
                            .p_2p5()
                            .rounded(px(4.0))
                            .border_2()
                            .border_color(ink)
                            .bg(tint)
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                v_flex()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(theme.foreground)
                                            .child(if ai_cfg.enabled {
                                                format!(
                                                    "AI Assistant: ENABLED ({})",
                                                    ai_cfg.backend.label()
                                                )
                                            } else {
                                                "AI Assistant: DISABLED (0 MB idle overhead)"
                                                    .to_string()
                                            }),
                                    )
                                    .child(
                                        div().text_xs().text_color(theme.muted_foreground).child(
                                            if ai_runtime_available {
                                                "Opt-in only. API keys are stored exclusively in OS Keychain."
                                            } else {
                                                "Preferences are saved; build with `--features ai` to activate live LLM calls."
                                            },
                                        ),
                                    ),
                            )
                            .child(
                                Button::new("ai-toggle-enabled")
                                    .when(ai_cfg.enabled, |b| {
                                        b.primary()
                                            .border_2()
                                            .border_color(ink)
                                            .shadow(brutal_shadow(is_dark, 2.0))
                                    })
                                    .when(!ai_cfg.enabled, |b| {
                                        b.outline().border_1().border_color(ink)
                                    })
                                    .xsmall()
                                    .label(if ai_cfg.enabled { "Enabled" } else { "Enable AI" })
                                    .on_click(move |_, window, _| {
                                        let mut g = st_enable.write();
                                        g.enabled = !g.enabled;
                                        window.refresh();
                                    }),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(theme.foreground)
                                    .child("Provider / Engine"),
                            )
                            .child(h_flex().gap_1p5().flex_wrap().children(
                                AiBackendKind::ALL.into_iter().enumerate().map(|(ix, kind)| {
                                    let st_b = ai_state.clone();
                                    let ep_b = endpoint_in.clone();
                                    let mod_b = model_in.clone();
                                    let active = ai_cfg.backend == kind;
                                    Button::new(("ai-backend", ix))
                                        .when(active, |b| {
                                            b.primary()
                                                .border_2()
                                                .border_color(ink)
                                                .shadow(brutal_shadow(is_dark, 2.0))
                                        })
                                        .when(!active, |b| b.outline().border_1().border_color(ink))
                                        .xsmall()
                                        .label(kind.label())
                                        .on_click(move |_, window, cx| {
                                            {
                                                let mut g = st_b.write();
                                                g.backend = kind;
                                                if !kind.default_endpoint().is_empty() {
                                                    g.endpoint_url =
                                                        kind.default_endpoint().to_string();
                                                }
                                                g.model = kind.default_model().to_string();
                                            }
                                            if !kind.default_endpoint().is_empty() {
                                                let ep = kind.default_endpoint().to_string();
                                                ep_b.update(cx, |s, cx| s.set_value(ep, window, cx));
                                            }
                                            let m = kind.default_model().to_string();
                                            mod_b.update(cx, |s, cx| s.set_value(m, window, cx));
                                            window.refresh();
                                        })
                                }),
                            )),
                    )
                    .when(!is_copilot, |d| {
                        d.child(
                            v_flex()
                                .gap_2()
                                .p_2p5()
                                .rounded(px(4.0))
                                .border_1()
                                .border_color(ink)
                                .bg(theme.sidebar)
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            div()
                                                .w(px(95.0))
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child("Endpoint URL"),
                                        )
                                        .child(div().flex_1().child(Input::new(&endpoint_in).xsmall())),
                                )
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            div()
                                                .w(px(95.0))
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child("Model"),
                                        )
                                        .child(div().flex_1().child(Input::new(&model_in).xsmall())),
                                )
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            div()
                                                .w(px(95.0))
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child("API Key"),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(Input::new(&api_key_in).xsmall().mask_toggle()),
                                        )
                                        .when(has_key, |row| {
                                            row.child(
                                                Button::new("ai-clear-key")
                                                    .ghost()
                                                    .xsmall()
                                                    .label("Clear")
                                                    .tooltip("Delete stored API key from OS Keychain")
                                                    .on_click(move |_, window, _| {
                                                        clr_btn_flag.set(true);
                                                        kp_btn.set(false);
                                                        window.refresh();
                                                    }),
                                            )
                                        }),
                                )
                                .child(div().text_xs().text_color(theme.muted_foreground).child(
                                    if ai_cfg.backend == AiBackendKind::Ollama {
                                        "Local Ollama requires no API key (runs against 127.0.0.1:11434)."
                                    } else if has_key {
                                        "API key is stored in OS Keychain. Leave blank to keep existing key."
                                    } else {
                                        "Enter your provider API key — saved securely in OS Keychain (never plaintext on disk)."
                                    },
                                )),
                        )
                    })
                    .when(is_copilot, |d| {
                        let copilot_snap = copilot_ui.read().clone();
                        let auth_check = copilot_auth.check_status.clone();
                        let auth_start = copilot_auth.sign_in_start.clone();
                        let auth_confirm = copilot_auth.sign_in_confirm.clone();
                        let auth_out = copilot_auth.sign_out.clone();
                        let ui_check = copilot_ui.clone();
                        let ui_start = copilot_ui.clone();
                        let ui_confirm = copilot_ui.clone();
                        let ui_out = copilot_ui.clone();
                        let bin_check = copilot_bin_in.clone();
                        let bin_start = copilot_bin_in.clone();
                        let bin_confirm = copilot_bin_in.clone();

                        d.child(
                            v_flex()
                                .gap_2()
                                .p_2p5()
                                .rounded(px(4.0))
                                .border_1()
                                .border_color(ink)
                                .bg(theme.sidebar)
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            div()
                                                .w(px(110.0))
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child("LSP Binary"),
                                        )
                                        .child(
                                            div().flex_1().child(Input::new(&copilot_bin_in).xsmall()),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            div()
                                                .w(px(110.0))
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child("Idle Shutdown (m)"),
                                        )
                                        .child(
                                            div()
                                                .w(px(90.0))
                                                .child(Input::new(&copilot_idle_in).xsmall()),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child("Auto-reaps subprocess after inactivity"),
                                        ),
                                )
                                .child(
                                    v_flex()
                                        .gap_2()
                                        .p_2p5()
                                        .rounded(px(4.0))
                                        .border_1()
                                        .border_color(ink)
                                        .bg(tint)
                                        .child(
                                            div()
                                                .w_full()
                                                .text_xs()
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .text_color(theme.foreground)
                                                .child(copilot_snap.status_text.clone()),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_1p5()
                                                .flex_wrap()
                                                .items_center()
                                                .child(
                                                    Button::new("cop-signin")
                                                        .primary()
                                                        .xsmall()
                                                        .border_1()
                                                        .border_color(ink)
                                                        .disabled(
                                                            copilot_snap.busy
                                                                || auth_start.is_none(),
                                                        )
                                                        .label("Sign in with GitHub")
                                                        .on_click(move |_, window, cx| {
                                                            let bin = bin_start
                                                                .read(cx)
                                                                .value()
                                                                .trim()
                                                                .to_string();
                                                            if let Some(cb) = &auth_start {
                                                                cb(
                                                                    bin,
                                                                    ui_start.clone(),
                                                                    window,
                                                                    cx,
                                                                );
                                                            }
                                                        }),
                                                )
                                                .child(
                                                    Button::new("cop-check")
                                                        .outline()
                                                        .xsmall()
                                                        .border_1()
                                                        .border_color(ink)
                                                        .disabled(
                                                            copilot_snap.busy
                                                                || auth_check.is_none(),
                                                        )
                                                        .label("Check Status")
                                                        .on_click(move |_, window, cx| {
                                                            let bin = bin_check
                                                                .read(cx)
                                                                .value()
                                                                .trim()
                                                                .to_string();
                                                            if let Some(cb) = &auth_check {
                                                                cb(
                                                                    bin,
                                                                    ui_check.clone(),
                                                                    window,
                                                                    cx,
                                                                );
                                                            }
                                                        }),
                                                )
                                                .child(
                                                    Button::new("cop-copy-install")
                                                        .outline()
                                                        .xsmall()
                                                        .border_1()
                                                        .border_color(ink)
                                                        .icon(Icon::empty().path("icons/copy.svg"))
                                                        .label("Copy Install Cmd")
                                                        .tooltip(
                                                            "Copy `npm install -g @github/copilot-language-server`",
                                                        )
                                                        .on_click(|_, _, cx| {
                                                            cx.write_to_clipboard(
                                                                ClipboardItem::new_string(
                                                                    "npm install -g @github/copilot-language-server"
                                                                        .to_string(),
                                                                ),
                                                            );
                                                        }),
                                                )
                                                .when(
                                                    copilot_snap.signed_in_user.is_some(),
                                                    |r| {
                                                        r.child(
                                                            Button::new("cop-signout")
                                                                .ghost()
                                                                .xsmall()
                                                                .disabled(
                                                                    copilot_snap.busy
                                                                        || auth_out.is_none(),
                                                                )
                                                                .label("Sign Out")
                                                                .on_click(move |_, window, cx| {
                                                                    if let Some(cb) = &auth_out {
                                                                        cb(
                                                                            ui_out.clone(),
                                                                            window,
                                                                            cx,
                                                                        );
                                                                    }
                                                                }),
                                                        )
                                                    },
                                                ),
                                        )
                                        .when_some(copilot_snap.device_flow.clone(), |box_d, df| {
                                            let code_copy = df.user_code.clone();
                                            let uri_open = df.verification_uri.clone();
                                            let code_confirm = df.user_code.clone();
                                            box_d.child(
                                                v_flex()
                                                    .mt_1()
                                                    .p_2()
                                                    .gap_1p5()
                                                    .rounded(px(4.0))
                                                    .border_2()
                                                    .border_color(ink)
                                                    .bg(theme.background)
                                                    .child(
                                                        h_flex()
                                                            .items_center()
                                                            .justify_between()
                                                            .child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(
                                                                        theme.muted_foreground,
                                                                    )
                                                                    .child(
                                                                        "One-time GitHub Device Code:",
                                                                    ),
                                                            )
                                                            .child(
                                                                div()
                                                                    .px_2()
                                                                    .py_0p5()
                                                                    .rounded(px(3.0))
                                                                    .border_1()
                                                                    .border_color(ink)
                                                                    .bg(tint)
                                                                    .font_family(mono.clone())
                                                                    .font_features(tabular_nums())
                                                                    .text_sm()
                                                                    .font_weight(
                                                                        gpui::FontWeight::EXTRA_BOLD,
                                                                    )
                                                                    .text_color(theme.foreground)
                                                                    .child(df.user_code.clone()),
                                                            ),
                                                    )
                                                    .child(
                                                        h_flex()
                                                            .gap_1p5()
                                                            .child(
                                                                Button::new("cop-copy-open")
                                                                    .outline()
                                                                    .xsmall()
                                                                    .border_1()
                                                                    .border_color(ink)
                                                                    .icon(
                                                                        Icon::empty()
                                                                            .path("icons/copy.svg"),
                                                                    )
                                                                    .label("Copy Code & Open GitHub")
                                                                    .on_click(move |_, _, cx| {
                                                                        cx.write_to_clipboard(
                                                                            ClipboardItem::new_string(
                                                                                code_copy.clone(),
                                                                            ),
                                                                        );
                                                                        cx.open_url(&uri_open);
                                                                    }),
                                                            )
                                                            .child(
                                                                Button::new("cop-confirm")
                                                                    .primary()
                                                                    .xsmall()
                                                                    .border_1()
                                                                    .border_color(ink)
                                                                    .disabled(
                                                                        copilot_snap.busy
                                                                            || auth_confirm
                                                                                .is_none(),
                                                                    )
                                                                    .label("Confirm Sign-In")
                                                                    .on_click(
                                                                        move |_, window, cx| {
                                                                            let bin = bin_confirm
                                                                                .read(cx)
                                                                                .value()
                                                                                .trim()
                                                                                .to_string();
                                                                            if let Some(cb) =
                                                                                &auth_confirm
                                                                            {
                                                                                cb(
                                                                                    bin,
                                                                                    code_confirm
                                                                                        .clone(),
                                                                                    ui_confirm
                                                                                        .clone(),
                                                                                    window,
                                                                                    cx,
                                                                                );
                                                                            }
                                                                        },
                                                                    ),
                                                            ),
                                                    ),
                                            )
                                        }),
                                )
                                .child(div().text_xs().text_color(theme.muted_foreground).child(
                                    "Requires `@github/copilot-language-server` (`npm i -g @github/copilot-language-server`). Spawns lazily on first completion and auto-kills when idle.",
                                )),
                        )
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .justify_between()
                            .child(
                                Button::new("ai-toggle-ghost")
                                    .outline()
                                    .xsmall()
                                    .border_1()
                                    .border_color(ink)
                                    .label(if ai_cfg.inline_ghost_text {
                                        "Inline Ghost-Text: ON"
                                    } else {
                                        "Inline Ghost-Text: OFF"
                                    })
                                    .on_click(move |_, window, _| {
                                        let mut g = st_ghost.write();
                                        g.inline_ghost_text = !g.inline_ghost_text;
                                        window.refresh();
                                    }),
                            )
                            .child(
                                Button::new("ai-toggle-privacy")
                                    .outline()
                                    .xsmall()
                                    .border_1()
                                    .border_color(ink)
                                    .label(if ai_cfg.allow_row_data {
                                        "Privacy: Row Data Allowed"
                                    } else {
                                        "Privacy: Schema-Only (DDL)"
                                    })
                                    .tooltip("Default Schema-Only guard prevents sending table rows to AI providers")
                                    .on_click(move |_, window, _| {
                                        let mut g = st_privacy.write();
                                        g.allow_row_data = !g.allow_row_data;
                                        window.refresh();
                                    }),
                            ),
                    )
                    .child(
                        h_flex()
                            .pt_1()
                            .justify_between()
                            .items_center()
                            .child(
                                Button::new("ai-open-prompt-btn")
                                    .outline()
                                    .xsmall()
                                    .border_1()
                                    .border_color(ink)
                                    .icon(Icon::empty().path("icons/bot.svg"))
                                    .label("Open Inline Prompt (⌘I)")
                                    .on_click(|_, window, cx| {
                                        window.close_dialog(cx);
                                        window.dispatch_action(Box::new(AiInlinePrompt), cx);
                                    }),
                            )
                            .child(
                                Button::new("ai-save-settings")
                                    .primary()
                                    .xsmall()
                                    .border_2()
                                    .border_color(ink)
                                    .shadow(brutal_shadow(is_dark, 2.0))
                                    .label("Save AI Settings")
                                    .on_click(move |_, window, cx| {
                                        let mut cfg = st_save.read().clone();
                                        let ep = ep_save.read(cx).value().trim().to_string();
                                        if !ep.is_empty() {
                                            cfg.endpoint_url = ep;
                                        }
                                        let model = mod_save.read(cx).value().trim().to_string();
                                        if !model.is_empty() {
                                            cfg.model = model;
                                        }
                                        let cbin = cbin_save.read(cx).value().trim().to_string();
                                        if !cbin.is_empty() {
                                            cfg.copilot_binary = cbin;
                                        }
                                        if let Ok(mins) =
                                            cidle_save.read(cx).value().trim().parse::<u64>()
                                        {
                                            cfg.copilot_idle_mins = mins.clamp(1, 240);
                                        }
                                        let typed_key =
                                            key_save.read(cx).value().trim().to_string();
                                        let api_key_update = if !typed_key.is_empty() {
                                            Some(Some(SecretString::new(typed_key)))
                                        } else if clr_flag.get() {
                                            Some(None)
                                        } else {
                                            None
                                        };
                                        if let Some(cb) = &save_cb {
                                            cb(
                                                AiSettingsSaveRequest {
                                                    config: cfg,
                                                    api_key_update,
                                                },
                                                window,
                                                cx,
                                            );
                                        }
                                        window.close_dialog(cx);
                                    }),
                            ),
                    )
                    .into_any_element()
            }

            SettingsTab::Keymap => v_flex()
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
                        .children(keymaps.into_iter().enumerate().map(|(ix, (label, keys))| {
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
                        })),
                )
                .into_any_element(),
        };

        dialog
            .title("Settings — Appearance, AI / Copilot & Keymap")
            .width(px(620.0))
            .child(v_flex().gap_3().child(tab_strip).child(body))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ai_settings_defaults_disabled_and_schema_only() {
        let cfg = AiSettingsConfig::default();
        assert!(!cfg.enabled);
        assert!(!cfg.allow_row_data);
        assert_eq!(cfg.backend, AiBackendKind::Ollama);
        let json = serde_json::to_string(&cfg).unwrap();
        assert!(!json.contains("api_key"));
        assert!(!json.contains("secret"));
    }
}
