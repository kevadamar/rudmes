//! Dialect-aware SQL statement splitter (`P2-03`).
//!
//! Accurately skips `;` inside single/double/backtick quotes, `--` line
//! comments, `/* ... */` block comments (including nested), PostgreSQL `$$` /
//! `$tag$` dollar-quoted bodies, MySQL `DELIMITER` overrides, and `BEGIN..END`
//! procedural blocks.

use rudmes_core::DialectId;

/// A single non-empty SQL statement with byte and 1-indexed line/column spans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatementSpan {
    pub sql: String,
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line: u32,
    pub start_col: u32,
    pub end_line: u32,
    pub end_col: u32,
}

/// Splits `input` into executable statements honoring `dialect` quoting rules.
#[must_use]
pub fn split_statements(input: &str, dialect: DialectId) -> Vec<StatementSpan> {
    let bytes = input.as_bytes();
    let mut out = Vec::new();
    let mut delimiter = ";".to_string();
    let mut stmt_start = 0usize;
    let mut i = 0usize;
    let mut begin_depth: usize = 0;

    let is_mysql = matches!(
        dialect,
        DialectId::MySql | DialectId::MariaDb | DialectId::TiDb | DialectId::SingleStore
    );
    let is_pg = matches!(
        dialect,
        DialectId::PostgreSql
            | DialectId::CockroachDb
            | DialectId::Redshift
            | DialectId::Greenplum
            | DialectId::YugabyteDb
    );

    while i < bytes.len() {
        // MySQL `DELIMITER <tok>` directive at start of line.
        if is_mysql && (i == 0 || bytes[i - 1] == b'\n') {
            let line_end = bytes[i..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len(), |off| i + off);
            let line_str = input[i..line_end].trim();
            if let Some(rest) = strip_prefix_ignore_ascii_case(line_str, "DELIMITER")
                && rest.starts_with(char::is_whitespace)
            {
                let next_delim = rest.trim();
                if !next_delim.is_empty() {
                    // Flush anything accumulated before the DELIMITER directive.
                    push_span(&mut out, input, stmt_start, i);
                    delimiter = next_delim.to_string();
                    i = (line_end + 1).min(bytes.len());
                    stmt_start = i;
                    continue;
                }
            }
        }

        let b = bytes[i];

        // Line comment `-- ...`
        if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        // MySQL `#` line comment
        if is_mysql && b == b'#' {
            i += 1;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        // Block comment `/* ... */` (nested on PostgreSQL).
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let mut depth = 1usize;
            i += 2;
            while i < bytes.len() && depth > 0 {
                if is_pg && bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }

        // Single-quoted string literal `'...'`
        if b == b'\'' {
            i += 1;
            while i < bytes.len() {
                if is_mysql && bytes[i] == b'\\' {
                    i += 1;
                    if let Some(ch) = input.get(i..).and_then(|s| s.chars().next()) {
                        i += ch.len_utf8();
                    }
                    continue;
                }
                if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }

        // Double-quoted or backtick identifier.
        if b == b'"' || (b == b'`' && is_mysql) {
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
            continue;
        }

        // PostgreSQL dollar-quoted string `$$...$$` or `$tag$...$tag$`.
        if is_pg
            && b == b'$'
            && let Some(tag) = match_dollar_tag(&input[i..])
        {
            i += tag.len();
            if let Some(close_rel) = input[i..].find(tag) {
                i += close_rel + tag.len();
            } else {
                i = bytes.len();
            }
            continue;
        }

        // Track standalone `BEGIN ... END` blocks when delimiter is default `;`.
        if delimiter == ";"
            && (b.is_ascii_alphabetic() || b == b'_')
            && (i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_'))
        {
            let word_end = bytes[i..]
                .iter()
                .position(|&c| !c.is_ascii_alphanumeric() && c != b'_')
                .map_or(bytes.len(), |off| i + off);
            let word = &input[i..word_end];
            if word.eq_ignore_ascii_case("BEGIN") {
                // Only treat as compound block if not a simple `BEGIN;` / `BEGIN TRANSACTION`.
                let rest = input[word_end..].trim_start();
                let starts_tx = rest.is_empty()
                    || rest.starts_with(';')
                    || strip_prefix_ignore_ascii_case(rest, "TRANSACTION").is_some()
                    || strip_prefix_ignore_ascii_case(rest, "WORK").is_some()
                    || strip_prefix_ignore_ascii_case(rest, "IMMEDIATE").is_some()
                    || strip_prefix_ignore_ascii_case(rest, "DEFERRED").is_some()
                    || strip_prefix_ignore_ascii_case(rest, "EXCLUSIVE").is_some();
                if !starts_tx {
                    begin_depth += 1;
                }
            } else if word.eq_ignore_ascii_case("END") && begin_depth > 0 {
                begin_depth -= 1;
            }
            i = word_end;
            continue;
        }

        // Statement delimiter match.
        if begin_depth == 0 && input[i..].starts_with(&delimiter) {
            push_span(&mut out, input, stmt_start, i);
            i += delimiter.len();
            stmt_start = i;
            continue;
        }

        i += input[i..].chars().next().map_or(1, char::len_utf8);
    }

    push_span(&mut out, input, stmt_start, bytes.len());
    out
}

/// Returns the statement enclosing `cursor_byte` (or the nearest preceding one).
#[must_use]
pub fn statement_at_offset(
    input: &str,
    cursor_byte: usize,
    dialect: DialectId,
) -> Option<StatementSpan> {
    let stmts = split_statements(input, dialect);
    if stmts.is_empty() {
        return None;
    }
    stmts
        .iter()
        .find(|s| cursor_byte >= s.start_byte && cursor_byte <= s.end_byte)
        .cloned()
        .or_else(|| {
            stmts
                .iter()
                .rev()
                .find(|s| s.start_byte <= cursor_byte)
                .cloned()
        })
        .or_else(|| stmts.first().cloned())
}

fn push_span(out: &mut Vec<StatementSpan>, input: &str, raw_start: usize, raw_end: usize) {
    let slice = &input[raw_start..raw_end];
    let trimmed_start_rel = slice
        .find(|c: char| !c.is_whitespace())
        .unwrap_or(slice.len());
    let content_start = raw_start + trimmed_start_rel;
    let trimmed = slice.trim();
    if trimmed.is_empty() || is_only_comments(trimmed) {
        return;
    }
    let content_end = content_start + trimmed.len();
    let (start_line, start_col) = byte_to_line_col(input, content_start);
    let (end_line, end_col) = byte_to_line_col(input, content_end);

    out.push(StatementSpan {
        sql: trimmed.to_string(),
        start_byte: content_start,
        end_byte: content_end,
        start_line,
        start_col,
        end_line,
        end_col,
    });
}

fn is_only_comments(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if bytes[i] == b'-' && bytes.get(i + 1) == Some(&b'-') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            return false;
        }
    }
    true
}

fn byte_to_line_col(input: &str, byte_idx: usize) -> (u32, u32) {
    let mut clamped = byte_idx.min(input.len());
    while clamped > 0 && !input.is_char_boundary(clamped) {
        clamped -= 1;
    }
    let prefix = &input[..clamped];
    let line = prefix.bytes().filter(|&b| b == b'\n').count() as u32 + 1;
    let col = prefix
        .rsplit('\n')
        .next()
        .map_or(1, |s| s.chars().count() as u32 + 1);
    (line, col)
}

fn match_dollar_tag(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'$') {
        return None;
    }
    if bytes.get(1) == Some(&b'$') {
        return Some(&s[..2]);
    }
    let mut i = 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'$' {
            return Some(&s[..=i]);
        }
        if !b.is_ascii_alphanumeric() && b != b'_' {
            return None;
        }
        i += 1;
    }
    None
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        s.get(prefix.len()..)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_ignoring_strings_comments_and_pg_dollar_quotes() {
        let sql = "
            -- first comment; not a split
            SELECT 'a;b''c' AS txt;
            CREATE FUNCTION demo() RETURNS void AS $fn$
            BEGIN
                PERFORM 1;
                PERFORM 2;
            END;
            $fn$ LANGUAGE plpgsql;
            SELECT 3;
        ";
        let stmts = split_statements(sql, DialectId::PostgreSql);
        assert_eq!(stmts.len(), 3);
        assert!(stmts[0].sql.contains("'a;b''c'"));
        assert!(stmts[1].sql.contains("$fn$"));
        assert!(stmts[2].sql.ends_with("SELECT 3"));
    }

    #[test]
    fn supports_mysql_delimiter_directive() {
        let sql = "
            DELIMITER $$
            CREATE PROCEDURE p()
            BEGIN
                SELECT 1;
                SELECT 2;
            END$$
            DELIMITER ;
            SELECT 3;
        ";
        let stmts = split_statements(sql, DialectId::MySql);
        assert_eq!(stmts.len(), 2);
        assert!(stmts[0].sql.starts_with("CREATE PROCEDURE"));
        assert_eq!(stmts[1].sql, "SELECT 3");
    }

    #[test]
    fn picks_statement_at_caret() {
        let sql = "SELECT 1;\nSELECT 2;\nSELECT 3;";
        let picked = statement_at_offset(sql, 12, DialectId::Sqlite).unwrap();
        assert_eq!(picked.sql, "SELECT 2");
        assert_eq!(picked.start_line, 2);
    }

    #[test]
    fn keeps_sqlite_trigger_begin_end_together() {
        let sql = "
            CREATE TRIGGER tr_log AFTER INSERT ON orders
            BEGIN
                INSERT INTO audit(msg) VALUES ('new');
                UPDATE stats SET n = n + 1;
            END;
            SELECT * FROM orders;
        ";
        let stmts = split_statements(sql, DialectId::Sqlite);
        assert_eq!(stmts.len(), 2);
        assert!(stmts[0].sql.contains("END"));
    }
}
