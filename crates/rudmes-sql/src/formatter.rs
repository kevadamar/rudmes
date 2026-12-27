//! Configurable dialect-aware SQL Formatter (`Cmd+Alt+L`, `P4-11`).

use crate::scope::is_sql_keyword;
use serde::{Deserialize, Serialize};

/// Formatting style options matching DataGrip's SQL code style settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormatOptions {
    pub uppercase_keywords: bool,
    pub indent_width: usize,
    pub leading_comma: bool,
    pub newline_before_clauses: bool,
}

impl Default for FormatOptions {
    fn default() -> Self {
        Self {
            uppercase_keywords: true,
            indent_width: 4,
            leading_comma: false,
            newline_before_clauses: true,
        }
    }
}

const MAJOR_CLAUSES: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "LEFT",
    "RIGHT",
    "INNER",
    "FULL",
    "CROSS",
    "JOIN",
    "GROUP",
    "ORDER",
    "HAVING",
    "LIMIT",
    "OFFSET",
    "UNION",
    "INTERSECT",
    "EXCEPT",
    "SET",
    "VALUES",
    "WITH",
];

/// Formats a SQL script while preserving string literals, comments, and quoted identifiers.
#[must_use]
pub fn format_sql(sql: &str, opts: &FormatOptions) -> String {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 32);
    let mut i = 0;
    let mut need_space = false;
    let indent = " ".repeat(opts.indent_width);

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            need_space = !out.is_empty() && !out.ends_with('\n') && !out.ends_with('(');
            i += 1;
            continue;
        }
        // Preserve line comments verbatim.
        if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            if need_space {
                out.push(' ');
            }
            let start = i;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            out.push_str(&sql[start..i]);
            out.push('\n');
            need_space = false;
            continue;
        }
        // Preserve block comments verbatim.
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            if need_space {
                out.push(' ');
            }
            let start = i;
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push_str(&sql[start..i]);
            need_space = true;
            continue;
        }
        // Preserve quoted literals/identifiers verbatim.
        if b == b'\'' || b == b'"' || b == b'`' {
            if need_space {
                out.push(' ');
            }
            let start = i;
            let q = b;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == q {
                    if bytes.get(i + 1) == Some(&q) {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push_str(&sql[start..i]);
            need_space = true;
            continue;
        }
        // Word / keyword
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let raw = &sql[start..i];
            let upper = raw.to_ascii_uppercase();
            let is_major = opts.newline_before_clauses
                && MAJOR_CLAUSES.contains(&upper.as_str())
                && !out.is_empty()
                && !out.ends_with('\n')
                && !out.ends_with("LEFT ")
                && !out.ends_with("RIGHT ")
                && !out.ends_with("INNER ")
                && !out.ends_with("FULL ")
                && !out.ends_with("CROSS ");

            if is_major && !(upper == "JOIN" && out.ends_with("OUTER ")) {
                out.push('\n');
                if matches!(
                    upper.as_str(),
                    "JOIN" | "LEFT" | "RIGHT" | "INNER" | "FULL" | "CROSS"
                ) {
                    out.push_str(&indent);
                }
            } else if need_space && !out.ends_with('.') {
                out.push(' ');
            }

            if is_sql_keyword(raw) {
                if opts.uppercase_keywords {
                    out.push_str(&upper);
                } else {
                    out.push_str(&raw.to_ascii_lowercase());
                }
            } else {
                out.push_str(raw);
            }
            need_space = true;
            continue;
        }
        // Punctuation
        let ch = sql[i..].chars().next().unwrap_or(' ');
        i += ch.len_utf8();
        match ch {
            ',' => {
                if opts.leading_comma {
                    out.push('\n');
                    out.push_str(&indent);
                    out.push_str(", ");
                    need_space = false;
                } else {
                    out.push(',');
                    need_space = true;
                }
            }
            ';' => {
                out.push_str(";\n");
                need_space = false;
            }
            '.' => {
                out.push('.');
                need_space = false;
            }
            '(' => {
                if need_space {
                    out.push(' ');
                }
                out.push('(');
                need_space = false;
            }
            ')' => {
                out.push(')');
                need_space = true;
            }
            _ => {
                if need_space {
                    out.push(' ');
                }
                out.push(ch);
                need_space = true;
            }
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_clauses_and_preserves_literals() {
        let raw = "select id,name from users where name = 'select from' order by id desc;";
        let formatted = format_sql(raw, &FormatOptions::default());
        assert!(formatted.contains("SELECT id, name\nFROM users\nWHERE name = 'select from'"));
        assert!(formatted.contains("ORDER BY id DESC;"));
    }
}
