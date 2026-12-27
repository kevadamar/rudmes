//! WCAG 2.1 luminance & contrast ratio helpers for theme verification.

/// Parses a `#RRGGBB` or `RRGGBB` hex color into `(r, g, b)` bytes.
#[must_use]
pub fn parse_hex_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let s = hex.strip_prefix('#').unwrap_or(hex);
    if s.len() != 6 || !s.is_ascii() {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some((r, g, b))
}

fn srgb_channel_to_linear(channel: u8) -> f64 {
    let c = f64::from(channel) / 255.0;
    if c <= 0.039_28 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Computes relative luminance per WCAG 2.1 (range `0.0..=1.0`).
#[must_use]
pub fn relative_luminance(rgb: (u8, u8, u8)) -> f64 {
    let r = srgb_channel_to_linear(rgb.0);
    let g = srgb_channel_to_linear(rgb.1);
    let b = srgb_channel_to_linear(rgb.2);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// Computes the WCAG contrast ratio between two `#RRGGBB` colors (`1.0..=21.0`).
#[must_use]
pub fn wcag_contrast_ratio(fg_hex: &str, bg_hex: &str) -> Option<f64> {
    let fg = relative_luminance(parse_hex_rgb(fg_hex)?);
    let bg = relative_luminance(parse_hex_rgb(bg_hex)?);
    let (light, dark) = if fg >= bg { (fg, bg) } else { (bg, fg) };
    Some((light + 0.05) / (dark + 0.05))
}

/// Returns `true` when the pair meets WCAG AA normal-text contrast (>= 4.5:1).
#[must_use]
pub fn meets_wcag_aa(fg_hex: &str, bg_hex: &str) -> bool {
    wcag_contrast_ratio(fg_hex, bg_hex).is_some_and(|ratio| ratio >= 4.5)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn black_on_white_is_21() {
        let ratio = wcag_contrast_ratio("#000000", "#FFFFFF").unwrap_or(0.0);
        assert!((ratio - 21.0).abs() < 0.01);
        assert!(meets_wcag_aa("#000000", "#FFFFFF"));
        assert!(!meets_wcag_aa("#CCCCCC", "#FFFFFF"));
    }
}
