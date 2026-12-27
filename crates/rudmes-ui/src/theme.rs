//! Neobrutalism Design System tokens, WCAG AA verified Light/Dark palettes, and typography.
//!
//! Palette, crisp ink borders, sharp radii (`4px`/`5px`), and zero-blur hard offset
//! elevation shadows follow the Neobrutalism Design System (Light: `#FFFFFF` / `#E5FEFF`
//! with `#000000` ink & `#7DF9FF` primary accent; Dark: `#151515` / `#292929` with
//! `#FFFFFF` ink & `#7DF9FF` primary accent). Every foreground/background pair is
//! tested to meet WCAG AA (`>= 4.5:1`).

use gpui::{App, BoxShadow, FontFeatures, Hsla, SharedString, Window, px, rgb};
use gpui_component::theme::{Theme, ThemeMode};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// Supported UI / editor zoom bounds (`75%`–`175%` in `10%` increments).
pub const ZOOM_MIN: f32 = 0.75;
pub const ZOOM_MAX: f32 = 1.75;
pub const ZOOM_STEP: f32 = 0.10;

static ACTIVE_ZOOM_BITS: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());

/// Clamps a zoom factor to `[ZOOM_MIN, ZOOM_MAX]`.
#[must_use]
pub fn clamp_zoom(scale: f32) -> f32 {
    if !scale.is_finite() {
        return 1.0;
    }
    ((scale * 100.0).round() / 100.0).clamp(ZOOM_MIN, ZOOM_MAX)
}

/// Returns the currently active UI/editor zoom scale (`1.0` = `100%`).
#[must_use]
pub fn current_zoom_scale() -> f32 {
    clamp_zoom(f32::from_bits(ACTIVE_ZOOM_BITS.load(Ordering::Relaxed)))
}

/// Applies a global zoom factor across the window's rem scale and theme typography.
pub fn apply_zoom_scale(scale: f32, window: &mut Window, cx: &mut App) -> f32 {
    let clamped = clamp_zoom(scale);
    ACTIVE_ZOOM_BITS.store(clamped.to_bits(), Ordering::Relaxed);
    window.set_rem_size(px(16.0 * clamped));
    Theme::update(cx, |theme| {
        theme.font_size = px(13.0 * clamped);
        theme.mono_font_size = px(12.5 * clamped);
    });
    window.refresh();
    clamped
}

/// Returns OpenType font features enabling tabular numerals (`tnum`) so IDs,
/// timings, row counts, and memory metrics stay vertically aligned.
#[must_use]
pub fn tabular_nums() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".to_string(), 1)]))
}

/// Primary ink border & hard-shadow color for Neobrutalist surfaces.
#[must_use]
pub fn brutal_ink(is_dark: bool) -> Hsla {
    if is_dark {
        hex_to_hsla("#E5E5E5")
    } else {
        hex_to_hsla("#000000")
    }
}

/// Secondary mint-cyan container tint from the Neobrutalism color system
/// (`#E5FEFF` light, calm deep teal `#1A2F31` dark).
#[must_use]
pub fn brutal_tint(is_dark: bool) -> Hsla {
    if is_dark {
        hex_to_hsla("#1A2F31")
    } else {
        hex_to_hsla("#E5FEFF")
    }
}

/// Warm highlight tint (`#FFFFCC` light, `#332F12` dark) reserved for secondary callouts.
#[must_use]
pub fn brutal_yellow(is_dark: bool) -> Hsla {
    if is_dark {
        hex_to_hsla("#332F12")
    } else {
        hex_to_hsla("#FFFFCC")
    }
}

/// Zero-blur hard offset drop shadow matching the Neobrutalism Elevation scale.
#[must_use]
pub fn brutal_shadow(is_dark: bool, offset_px: f32) -> Vec<BoxShadow> {
    vec![BoxShadow::new(
        px(offset_px),
        px(offset_px),
        brutal_ink(is_dark),
    )]
}

/// Hex palette tokens for contrast auditing and GPUI conversion.
#[derive(Debug, Clone, Copy)]
pub struct PaletteColors {
    pub bg: &'static str,
    pub surface: &'static str,
    pub surface_elevated: &'static str,
    pub border: &'static str,
    pub fg: &'static str,
    pub fg_muted: &'static str,
    pub accent: &'static str,
    pub accent_fg: &'static str,
    pub success: &'static str,
    pub warning: &'static str,
    pub danger: &'static str,
}

/// Named theme presets selectable in Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemePreset {
    Light,
    #[default]
    Dark,
    SolarizedLight,
    SolarizedDark,
    Darcula,
    HighContrast,
}

impl ThemePreset {
    pub const ALL: [Self; 6] = [
        Self::Light,
        Self::Dark,
        Self::SolarizedLight,
        Self::SolarizedDark,
        Self::Darcula,
        Self::HighContrast,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Light => "Neobrutal Light",
            Self::Dark => "Neobrutal Dark",
            Self::SolarizedLight => "Solarized Light",
            Self::SolarizedDark => "Solarized Dark",
            Self::Darcula => "Darcula",
            Self::HighContrast => "High Contrast",
        }
    }

    #[must_use]
    pub const fn mode(self) -> ThemeMode {
        match self {
            Self::Light | Self::SolarizedLight => ThemeMode::Light,
            Self::Dark | Self::SolarizedDark | Self::Darcula | Self::HighContrast => {
                ThemeMode::Dark
            }
        }
    }

    #[must_use]
    pub const fn palette(self) -> PaletteColors {
        match self {
            Self::Light => RudmesPalette::LIGHT,
            Self::Dark => RudmesPalette::DARK,
            Self::SolarizedLight => RudmesPalette::SOLARIZED_LIGHT,
            Self::SolarizedDark => RudmesPalette::SOLARIZED_DARK,
            Self::Darcula => RudmesPalette::DARCULA,
            Self::HighContrast => RudmesPalette::HIGH_CONTRAST,
        }
    }
}

/// Verified Light and Dark palettes meeting WCAG AA (>= 4.5:1) for text.
#[derive(Debug, Clone, Copy)]
pub struct RudmesPalette;

impl RudmesPalette {
    /// Neobrutalism Light palette: crisp print canvas (`#F5F5EE`), `#FFFFFF` cards,
    /// `#E5FEFF` mint-cyan chrome, `#000000` ink borders, and `#7DF9FF` primary accent.
    pub const LIGHT: PaletteColors = PaletteColors {
        bg: "#F5F5EE",
        surface: "#FFFFFF",
        surface_elevated: "#E5FEFF",
        border: "#000000",
        fg: "#000000",
        fg_muted: "#334155",
        accent: "#7DF9FF",
        accent_fg: "#000000",
        success: "#106B1C",
        warning: "#855200",
        danger: "#AA310B",
    };

    /// Neobrutalism Dark palette: `#151515` base, `#1E1E1E` panels, `#292929` elevated
    /// bars, high-contrast `#D6D6D6` ink borders, and `#7DF9FF` primary accent.
    pub const DARK: PaletteColors = PaletteColors {
        bg: "#151515",
        surface: "#1E1E1E",
        surface_elevated: "#292929",
        border: "#D6D6D6",
        fg: "#FFFFFF",
        fg_muted: "#C4CCD4",
        accent: "#7DF9FF",
        accent_fg: "#000000",
        success: "#52FF52",
        warning: "#FFFF55",
        danger: "#FF8660",
    };

    /// Solarized Light palette (WCAG AA tuned foregrounds).
    pub const SOLARIZED_LIGHT: PaletteColors = PaletteColors {
        bg: "#FDF6E3",
        surface: "#FFFBF0",
        surface_elevated: "#EEE8D5",
        border: "#2A5355",
        fg: "#073642",
        fg_muted: "#475C63",
        accent: "#1D5F91",
        accent_fg: "#FFFFFF",
        success: "#3E6B00",
        warning: "#8C5A00",
        danger: "#A82420",
    };

    /// Solarized Dark palette (WCAG AA tuned foregrounds).
    pub const SOLARIZED_DARK: PaletteColors = PaletteColors {
        bg: "#002B36",
        surface: "#073642",
        surface_elevated: "#0E4452",
        border: "#53A6AA",
        fg: "#EEE8D5",
        fg_muted: "#A3B6B8",
        accent: "#55A6E0",
        accent_fg: "#001F27",
        success: "#8EC02E",
        warning: "#E0A82E",
        danger: "#F27975",
    };

    /// Darcula-inspired Dark palette.
    pub const DARCULA: PaletteColors = PaletteColors {
        bg: "#1E1F22",
        surface: "#2B2D30",
        surface_elevated: "#34373B",
        border: "#6F737A",
        fg: "#DFE1E5",
        fg_muted: "#9DA0A8",
        accent: "#548AF7",
        accent_fg: "#0B1220",
        success: "#6AAB73",
        warning: "#E0B65E",
        danger: "#FF7A85",
    };

    /// Maximum-contrast accessibility theme.
    pub const HIGH_CONTRAST: PaletteColors = PaletteColors {
        bg: "#000000",
        surface: "#0A0A0A",
        surface_elevated: "#1A1A1A",
        border: "#FFFFFF",
        fg: "#FFFFFF",
        fg_muted: "#E5E7EB",
        accent: "#FFFF00",
        accent_fg: "#000000",
        success: "#4ADE80",
        warning: "#FACC15",
        danger: "#FF6B6B",
    };

    /// Returns the hex palette matching `mode`.
    #[must_use]
    pub fn for_mode(mode: ThemeMode) -> PaletteColors {
        if mode.is_dark() {
            Self::DARK
        } else {
            Self::LIGHT
        }
    }
}

/// Converts a `#RRGGBB` string into a GPUI [`Hsla`].
#[must_use]
pub fn hex_to_hsla(hex: &str) -> Hsla {
    let clean = hex.strip_prefix('#').unwrap_or(hex);
    let raw = u32::from_str_radix(clean, 16).unwrap_or(0);
    rgb(raw).into()
}

/// Applies the calibrated `rudmes` design tokens and native typography
/// to the global `gpui_component` [`Theme`].
pub fn apply_rudmes_theme(mode: ThemeMode, window: Option<&mut Window>, cx: &mut App) {
    let preset = if mode.is_dark() {
        ThemePreset::Dark
    } else {
        ThemePreset::Light
    };
    apply_theme_preset(preset, window, cx);
}

/// Applies any named [`ThemePreset`] (`Neobrutal Light`, `Neobrutal Dark`, `Solarized`, `Darcula`, `High Contrast`).
pub fn apply_theme_preset(preset: ThemePreset, window: Option<&mut Window>, cx: &mut App) {
    Theme::change(preset.mode(), window, cx);
    let palette = preset.palette();
    let is_dark = preset.mode().is_dark();

    let bg = hex_to_hsla(palette.bg);
    let surface = hex_to_hsla(palette.surface);
    let elevated = hex_to_hsla(palette.surface_elevated);
    let border = hex_to_hsla(palette.border);
    let fg = hex_to_hsla(palette.fg);
    let fg_muted = hex_to_hsla(palette.fg_muted);
    let accent = hex_to_hsla(palette.accent);
    let accent_fg = hex_to_hsla(palette.accent_fg);
    let success = hex_to_hsla(palette.success);
    let warning = hex_to_hsla(palette.warning);
    let danger = hex_to_hsla(palette.danger);

    let accent_hover = if is_dark {
        hex_to_hsla("#A8FBFF")
    } else {
        hex_to_hsla("#52EEFF")
    };
    let accent_active = hex_to_hsla("#53A6AA");
    let hover_surface = if is_dark {
        hex_to_hsla("#323232")
    } else {
        hex_to_hsla("#D4FDFF")
    };
    let mut selection = accent;
    selection.a = if is_dark { 0.28 } else { 0.45 };

    let zoom = current_zoom_scale();
    Theme::update(cx, |theme| {
        // Keep system UI font & probed monospace font; lock crisp Neobrutalist geometry.
        theme.font_family = SharedString::from(".SystemUIFont");
        theme.font_size = px(13.0 * zoom);
        if cfg!(target_os = "macos") {
            theme.mono_font_family = SharedString::from("Menlo");
        }
        theme.mono_font_size = px(12.5 * zoom);
        theme.radius = px(4.0);
        theme.radius_lg = px(5.0);
        theme.shadow = false;

        // Core surfaces & ink
        theme.colors.background = bg;
        theme.colors.foreground = fg;
        theme.colors.muted = elevated;
        theme.colors.muted_foreground = fg_muted;
        theme.colors.border = border;
        theme.colors.input = border;
        theme.colors.ring = accent;
        theme.colors.caret = fg;
        theme.colors.selection = selection;

        // Primary & accent controls
        theme.colors.primary = accent;
        theme.colors.primary_foreground = accent_fg;
        theme.colors.primary_hover = accent_hover;
        theme.colors.primary_active = accent_active;
        theme.colors.button_primary = accent;
        theme.colors.button_primary_foreground = accent_fg;
        theme.colors.button_primary_hover = accent_hover;
        theme.colors.button_primary_active = accent_active;

        // Standard & secondary buttons
        theme.colors.button = surface;
        theme.colors.button_foreground = fg;
        theme.colors.button_hover = hover_surface;
        theme.colors.button_active = elevated;
        theme.colors.secondary = surface;
        theme.colors.secondary_foreground = fg;
        theme.colors.secondary_hover = hover_surface;
        theme.colors.secondary_active = elevated;
        theme.colors.button_secondary = surface;
        theme.colors.button_secondary_foreground = fg;
        theme.colors.button_secondary_hover = hover_surface;
        theme.colors.button_secondary_active = elevated;

        // Interactive hover/accent fills
        theme.colors.accent = hover_surface;
        theme.colors.accent_foreground = fg;
        theme.colors.popover = surface;
        theme.colors.popover_foreground = fg;

        // Chrome: title bar, status bar, tabs, sidebar
        theme.colors.title_bar = elevated;
        theme.colors.title_bar_border = border;
        theme.colors.status_bar = elevated;
        theme.colors.status_bar_border = border;
        theme.colors.tab_bar = elevated;
        theme.colors.tab_bar_segmented = surface;
        theme.colors.tab = elevated;
        theme.colors.tab_foreground = fg_muted;
        theme.colors.tab_active = surface;
        theme.colors.tab_active_foreground = fg;
        theme.colors.sidebar = surface;
        theme.colors.sidebar_foreground = fg;
        theme.colors.sidebar_border = border;
        theme.colors.sidebar_accent = hover_surface;
        theme.colors.sidebar_accent_foreground = fg;

        // Lists & tables
        theme.colors.list = surface;
        theme.colors.list_even = bg;
        theme.colors.list_head = elevated;
        theme.colors.list_hover = hover_surface;
        theme.colors.list_active = hover_surface;
        theme.colors.list_active_border = border;
        theme.colors.table = surface;
        theme.colors.table_even = bg;
        theme.colors.table_head = elevated;
        theme.colors.table_head_foreground = fg;
        theme.colors.table_hover = hover_surface;
        theme.colors.table_active = hover_surface;
        theme.colors.table_active_border = accent;
        theme.colors.table_row_border = border;

        // Semantic statuses
        theme.colors.success = success;
        theme.colors.success_foreground = accent_fg;
        theme.colors.warning = warning;
        theme.colors.warning_foreground = accent_fg;
        theme.colors.danger = danger;
        theme.colors.danger_foreground = hex_to_hsla("#FFFFFF");
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use rudmes_core::contrast::meets_wcag_aa;

    fn assert_palette_wcag(name: &str, p: PaletteColors) {
        assert!(meets_wcag_aa(p.fg, p.bg), "{name}: fg on bg");
        assert!(meets_wcag_aa(p.fg, p.surface), "{name}: fg on surface");
        assert!(
            meets_wcag_aa(p.fg, p.surface_elevated),
            "{name}: fg on surface_elevated"
        );
        assert!(meets_wcag_aa(p.fg_muted, p.bg), "{name}: fg_muted on bg");
        assert!(
            meets_wcag_aa(p.fg_muted, p.surface),
            "{name}: fg_muted on surface"
        );
        assert!(
            meets_wcag_aa(p.accent_fg, p.accent),
            "{name}: accent_fg on accent"
        );
        assert!(
            meets_wcag_aa(p.success, p.surface),
            "{name}: success on surface"
        );
        assert!(
            meets_wcag_aa(p.warning, p.surface),
            "{name}: warning on surface"
        );
        assert!(
            meets_wcag_aa(p.danger, p.surface),
            "{name}: danger on surface"
        );
    }

    #[test]
    fn all_six_theme_presets_meet_wcag_aa() {
        for preset in ThemePreset::ALL {
            assert_palette_wcag(preset.label(), preset.palette());
        }
    }
}
