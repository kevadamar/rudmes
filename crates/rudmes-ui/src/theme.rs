//! Design system tokens, WCAG AA verified Light/Dark palettes, and typography.

use gpui::{App, FontFeatures, Hsla, SharedString, Window, px, rgb};
use gpui_component::theme::{Theme, ThemeMode};
use std::sync::Arc;

/// Returns OpenType font features enabling tabular numerals (`tnum`) so IDs,
/// timings, row counts, and memory metrics stay vertically aligned.
#[must_use]
pub fn tabular_nums() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".to_string(), 1)]))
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

/// Named theme presets selectable in Settings (`P7-05`).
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
            Self::Light => "Light",
            Self::Dark => "Dark",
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
    /// Calm macOS-native Light palette.
    pub const LIGHT: PaletteColors = PaletteColors {
        bg: "#F8FAFC",
        surface: "#FFFFFF",
        surface_elevated: "#F1F5F9",
        border: "#CBD5E1",
        fg: "#0F172A",
        fg_muted: "#475569",
        accent: "#1D4ED8",
        accent_fg: "#FFFFFF",
        success: "#047857",
        warning: "#92400E",
        danger: "#B91C1C",
    };

    /// Crisp low-glare Dark palette.
    pub const DARK: PaletteColors = PaletteColors {
        bg: "#0F1115",
        surface: "#161920",
        surface_elevated: "#1E222B",
        border: "#2D3340",
        fg: "#F1F5F9",
        fg_muted: "#94A3B8",
        accent: "#3B82F6",
        accent_fg: "#0B1220",
        success: "#34D399",
        warning: "#FBBF24",
        danger: "#F87171",
    };

    /// Solarized Light palette (WCAG AA tuned foregrounds).
    pub const SOLARIZED_LIGHT: PaletteColors = PaletteColors {
        bg: "#FDF6E3",
        surface: "#FFFBF0",
        surface_elevated: "#EEE8D5",
        border: "#C9C1AA",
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
        border: "#295B68",
        fg: "#EEE8D5",
        fg_muted: "#A3B6B8",
        accent: "#55A6E0",
        accent_fg: "#001F27",
        success: "#8EC02E",
        warning: "#E0A82E",
        danger: "#F27975",
    };

    /// JetBrains Darcula-inspired Dark palette.
    pub const DARCULA: PaletteColors = PaletteColors {
        bg: "#1E1F22",
        surface: "#2B2D30",
        surface_elevated: "#34373B",
        border: "#4B4E54",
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
        accent: "#60A5FA",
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

/// Applies the calibrated `rudmes` design tokens and native macOS typography
/// to the global `gpui_component` [`Theme`].
pub fn apply_rudmes_theme(mode: ThemeMode, window: Option<&mut Window>, cx: &mut App) {
    let preset = if mode.is_dark() {
        ThemePreset::Dark
    } else {
        ThemePreset::Light
    };
    apply_theme_preset(preset, window, cx);
}

/// Applies any named [`ThemePreset`] (`Light`, `Dark`, `Solarized`, `Darcula`, `High Contrast`).
pub fn apply_theme_preset(preset: ThemePreset, window: Option<&mut Window>, cx: &mut App) {
    Theme::change(preset.mode(), window, cx);
    let palette = preset.palette();

    Theme::update(cx, |theme| {
        // Native macOS system UI font (SF Pro) and Menlo/SF Mono monospace.
        theme.font_family = SharedString::from(".SystemUIFont");
        theme.font_size = px(13.0);
        theme.mono_font_family = if cfg!(target_os = "macos") {
            SharedString::from("Menlo")
        } else {
            SharedString::from("monospace")
        };
        theme.mono_font_size = px(12.5);
        theme.radius = px(6.0);
        theme.radius_lg = px(10.0);

        // Apply calibrated surface, text, border, and accent colors.
        theme.colors.background = hex_to_hsla(palette.bg);
        theme.colors.foreground = hex_to_hsla(palette.fg);
        theme.colors.muted = hex_to_hsla(palette.surface_elevated);
        theme.colors.muted_foreground = hex_to_hsla(palette.fg_muted);
        theme.colors.border = hex_to_hsla(palette.border);
        theme.colors.primary = hex_to_hsla(palette.accent);
        theme.colors.primary_foreground = hex_to_hsla(palette.accent_fg);
        theme.colors.title_bar = hex_to_hsla(palette.surface_elevated);
        theme.colors.title_bar_border = hex_to_hsla(palette.border);
        theme.colors.tab_bar = hex_to_hsla(palette.surface_elevated);
        theme.colors.tab_active = hex_to_hsla(palette.surface);
        theme.colors.tab_active_foreground = hex_to_hsla(palette.fg);
        theme.colors.secondary = hex_to_hsla(palette.surface_elevated);
        theme.colors.secondary_foreground = hex_to_hsla(palette.fg);
        theme.colors.sidebar = hex_to_hsla(palette.surface);
        theme.colors.sidebar_border = hex_to_hsla(palette.border);
        theme.colors.success = hex_to_hsla(palette.success);
        theme.colors.warning = hex_to_hsla(palette.warning);
        theme.colors.danger = hex_to_hsla(palette.danger);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use rudmes_core::contrast::meets_wcag_aa;

    fn assert_palette_wcag(name: &str, p: PaletteColors) {
        assert!(meets_wcag_aa(p.fg, p.bg), "{name}: fg on bg");
        assert!(meets_wcag_aa(p.fg, p.surface), "{name}: fg on surface");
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
