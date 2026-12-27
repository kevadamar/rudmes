//! Binary/LOB/Image detection and Hex+ASCII dump formatter (`P3-16`).

/// Detected payload kind for the Value Editor & Binary/Image Viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LobKind {
    Empty,
    Png,
    Jpeg,
    Gif,
    WebP,
    Svg,
    Json,
    Xml,
    Html,
    Sql,
    PlainText,
    Binary,
}

impl LobKind {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Empty => "Empty",
            Self::Png => "Image (PNG)",
            Self::Jpeg => "Image (JPEG)",
            Self::Gif => "Image (GIF)",
            Self::WebP => "Image (WebP)",
            Self::Svg => "Image (SVG)",
            Self::Json => "JSON",
            Self::Xml => "XML",
            Self::Html => "HTML",
            Self::Sql => "SQL",
            Self::PlainText => "Text",
            Self::Binary => "Binary",
        }
    }

    #[must_use]
    pub const fn is_image(self) -> bool {
        matches!(
            self,
            Self::Png | Self::Jpeg | Self::Gif | Self::WebP | Self::Svg
        )
    }
}

/// Sniffs raw bytes to detect image magic numbers, structured markup, or binary blobs.
#[must_use]
pub fn detect_lob_kind(bytes: &[u8]) -> LobKind {
    if bytes.is_empty() {
        return LobKind::Empty;
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return LobKind::Png;
    }
    if bytes.starts_with(b"\xFF\xD8\xFF") {
        return LobKind::Jpeg;
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return LobKind::Gif;
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return LobKind::WebP;
    }

    let Ok(text) = std::str::from_utf8(bytes) else {
        return LobKind::Binary;
    };
    let trimmed = text.trim_start();
    if trimmed.starts_with("<svg") || (trimmed.starts_with("<?xml") && trimmed.contains("<svg")) {
        return LobKind::Svg;
    }
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && serde_json::from_str::<serde_json::Value>(trimmed).is_ok()
    {
        return LobKind::Json;
    }
    let lower = trimmed
        .chars()
        .take(32)
        .collect::<String>()
        .to_ascii_lowercase();
    if lower.starts_with("<!doctype html") || lower.starts_with("<html") {
        return LobKind::Html;
    }
    if lower.starts_with("<?xml") || (trimmed.starts_with('<') && trimmed.contains('>')) {
        return LobKind::Xml;
    }
    if lower.starts_with("select ")
        || lower.starts_with("with ")
        || lower.starts_with("insert ")
        || lower.starts_with("update ")
        || lower.starts_with("delete ")
        || lower.starts_with("create ")
    {
        return LobKind::Sql;
    }
    if bytes.iter().any(|&b| b < 0x09 || (b > 0x0D && b < 0x20)) {
        return LobKind::Binary;
    }
    LobKind::PlainText
}

/// Formats up to `max_bytes` as a canonical 16-byte-per-line Hex + ASCII dump.
#[must_use]
pub fn format_hex_dump(bytes: &[u8], max_bytes: usize) -> String {
    use std::fmt::Write;
    let slice = &bytes[..bytes.len().min(max_bytes)];
    let mut out = String::new();
    for (row_idx, chunk) in slice.chunks(16).enumerate() {
        let offset = row_idx * 16;
        let _ = write!(&mut out, "{offset:08X}  ");
        for i in 0..16 {
            if let Some(b) = chunk.get(i) {
                let _ = write!(&mut out, "{b:02X} ");
            } else {
                out.push_str("   ");
            }
            if i == 7 {
                out.push(' ');
            }
        }
        out.push_str(" |");
        for &b in chunk {
            let ch = if (0x20..=0x7E).contains(&b) {
                b as char
            } else {
                '.'
            };
            out.push(ch);
        }
        out.push_str("|\n");
    }
    if bytes.len() > max_bytes {
        let _ = writeln!(
            &mut out,
            "… ({} more bytes truncated in preview)",
            bytes.len() - max_bytes
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_png_json_and_formats_hex_dump() {
        assert_eq!(detect_lob_kind(b"\x89PNG\r\n\x1a\n\x00"), LobKind::Png);
        assert!(detect_lob_kind(b"\x89PNG\r\n\x1a\n\x00").is_image());
        assert_eq!(detect_lob_kind(br#"{"ok":true}"#), LobKind::Json);
        assert_eq!(detect_lob_kind(b"\x00\x01\xFF"), LobKind::Binary);

        let dump = format_hex_dump(b"Hello\x00World!", 64);
        assert!(dump.contains("00000000  48 65 6C 6C 6F 00"));
        assert!(dump.contains("|Hello.World!|"));
    }
}
