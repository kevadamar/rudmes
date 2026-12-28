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

/// One executable SQL candidate at the current caret position (DataGrip-style
/// "Choose statement to execute": inner subquery / CTE body vs. full statement).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionCandidate {
    pub label: String,
    pub sql: String,
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line: u32,
    pub end_line: u32,
    pub is_subquery: bool,
}

/// Splits `input` into executable statements honoring `dialect` quoting rules,
/// semicolons / MySQL `DELIMITER`, `BEGIN..END` procedural blocks, and DataGrip-style
/// blank-line boundaries before new top-level SQL statements.
#[must_use]
pub fn split_statements(input: &str, dialect: DialectId) -> Vec<StatementSpan> {
    let bytes = input.as_bytes();
    let mut out = Vec::new();
    let mut delimiter = ";".to_string();
    let mut stmt_start = 0usize;
    let mut i = 0usize;
    let mut begin_depth: usize = 0;
    let mut paren_depth: usize = 0;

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

        // Track parenthesis depth so subqueries / CTEs / DDL column lists are never split.
        if b == b'(' {
            paren_depth += 1;
            i += 1;
            continue;
        }
        if b == b')' {
            paren_depth = paren_depth.saturating_sub(1);
            i += 1;
            continue;
        }

        // DataGrip-style blank-line boundary between two top-level statements without `;`.
        if delimiter == ";"
            && begin_depth == 0
            && paren_depth == 0
            && b == b'\n'
            && let Some(next_start) = find_blank_line_split_target(input, stmt_start, i, is_mysql)
        {
            push_span(&mut out, input, stmt_start, i);
            stmt_start = next_start;
            i = next_start;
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

/// Returns executable SQL candidates at `cursor_byte` ordered innermost → outermost
/// (matching DataGrip's "Choose statement to execute" popup when the caret is inside
/// a subquery or CTE body `(SELECT ...)`).
#[must_use]
pub fn execution_candidates_at_offset(
    input: &str,
    cursor_byte: usize,
    dialect: DialectId,
) -> Vec<ExecutionCandidate> {
    let Some(stmt) = statement_at_offset(input, cursor_byte, dialect) else {
        return Vec::new();
    };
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

    let mut subqueries = find_enclosing_subqueries(input, &stmt, cursor_byte, is_mysql, is_pg);
    // Smallest (innermost) subquery first, matching DataGrip.
    subqueries.sort_by_key(|c| c.end_byte.saturating_sub(c.start_byte));

    let stmt_label = if stmt.start_line == stmt.end_line {
        format!("Statement (L{})", stmt.start_line)
    } else {
        format!("Statement (L{}–L{})", stmt.start_line, stmt.end_line)
    };
    let outer = ExecutionCandidate {
        label: stmt_label,
        sql: stmt.sql.clone(),
        start_byte: stmt.start_byte,
        end_byte: stmt.end_byte,
        start_line: stmt.start_line,
        end_line: stmt.end_line,
        is_subquery: false,
    };

    let mut out = Vec::with_capacity(subqueries.len() + 1);
    for sq in subqueries {
        if sq.sql != outer.sql
            && !out
                .iter()
                .any(|existing: &ExecutionCandidate| existing.sql == sq.sql)
        {
            out.push(sq);
        }
    }
    out.push(outer);
    out
}

fn find_enclosing_subqueries(
    input: &str,
    stmt: &StatementSpan,
    cursor_byte: usize,
    is_mysql: bool,
    is_pg: bool,
) -> Vec<ExecutionCandidate> {
    let Some(slice) = input.get(stmt.start_byte..stmt.end_byte) else {
        return Vec::new();
    };
    let bytes = slice.as_bytes();
    let mut stack: Vec<usize> = Vec::new();
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if is_mysql && b == b'#' {
            i += 1;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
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
        if b == b'\'' {
            i += 1;
            while i < bytes.len() {
                if is_mysql && bytes[i] == b'\\' {
                    i += 1;
                    if let Some(ch) = slice.get(i..).and_then(|s| s.chars().next()) {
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
        if is_pg
            && b == b'$'
            && let Some(tag) = match_dollar_tag(&slice[i..])
        {
            i += tag.len();
            if let Some(close_rel) = slice[i..].find(tag) {
                i += close_rel + tag.len();
            } else {
                i = bytes.len();
            }
            continue;
        }

        if b == b'(' {
            stack.push(i);
            i += 1;
            continue;
        }
        if b == b')' {
            if let Some(open_rel) = stack.pop() {
                let abs_open = stmt.start_byte + open_rel;
                let abs_close = stmt.start_byte + i;
                if cursor_byte > abs_open && cursor_byte <= abs_close {
                    let inner_raw = &slice[(open_rel + 1)..i];
                    let trimmed = inner_raw.trim();
                    if let Some(first_kw) = first_sql_keyword(trimmed, is_mysql)
                        && (first_kw.eq_ignore_ascii_case("SELECT")
                            || first_kw.eq_ignore_ascii_case("WITH"))
                    {
                        let leading_ws = inner_raw.find(|c: char| !c.is_whitespace()).unwrap_or(0);
                        let abs_start = abs_open + 1 + leading_ws;
                        let abs_end = abs_start + trimmed.len();
                        let (start_line, _) = byte_to_line_col(input, abs_start);
                        let (end_line, _) = byte_to_line_col(input, abs_end);
                        let label = if start_line == end_line {
                            format!("Subquery (L{start_line})")
                        } else {
                            format!("Subquery (L{start_line}–L{end_line})")
                        };
                        out.push(ExecutionCandidate {
                            label,
                            sql: trimmed.to_string(),
                            start_byte: abs_start,
                            end_byte: abs_end,
                            start_line,
                            end_line,
                            is_subquery: true,
                        });
                    }
                }
            }
            i += 1;
            continue;
        }

        i += slice[i..].chars().next().map_or(1, char::len_utf8);
    }

    out
}

/// Checks if a newline at `nl_idx` starts a blank-line boundary followed by an unambiguous
/// new top-level SQL statement. Returns the byte offset right after the blank line if so.
fn find_blank_line_split_target(
    input: &str,
    stmt_start: usize,
    nl_idx: usize,
    is_mysql: bool,
) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut p = nl_idx + 1;
    // Skip horizontal spaces/CR on the line immediately following `\n`.
    while p < bytes.len() && matches!(bytes[p], b' ' | b'\t' | b'\r') {
        p += 1;
    }
    // Must actually be a blank line (`\n`).
    if bytes.get(p) != Some(&b'\n') {
        return None;
    }
    let after_first_blank = p + 1;

    // Prior segment must contain actual SQL (not empty or comments-only).
    let prev = input.get(stmt_start..nl_idx)?.trim();
    if prev.is_empty() || is_only_comments(prev) {
        return None;
    }

    // Look ahead past consecutive blank lines and leading comments to inspect next keyword.
    let next_slice = input.get(after_first_blank..)?;
    let next_kw = first_sql_keyword(next_slice, is_mysql)?;
    if !is_top_level_statement_starter(next_kw) {
        return None;
    }

    let last_tok = last_sql_token(prev, is_mysql).unwrap_or("");
    let first_prev_kw = first_sql_keyword(prev, is_mysql).unwrap_or("");

    // Guard valid multi-line single statements that happen to contain a blank line.
    if next_kw.eq_ignore_ascii_case("SELECT") {
        if matches_any_ci(
            last_tok,
            &[
                "AS",
                "UNION",
                "ALL",
                "INTERSECT",
                "EXCEPT",
                "DISTINCT",
                "(",
                ",",
            ],
        ) {
            return None;
        }
        if first_prev_kw.eq_ignore_ascii_case("WITH") && last_tok == ")" {
            return None;
        }
        if (first_prev_kw.eq_ignore_ascii_case("INSERT")
            || first_prev_kw.eq_ignore_ascii_case("REPLACE"))
            && !contains_keyword_ci(prev, "VALUES")
            && !contains_keyword_ci(prev, "SELECT")
        {
            return None;
        }
    }
    if next_kw.eq_ignore_ascii_case("BEGIN")
        && matches_any_ci(last_tok, &["AS", "THEN", "DO", "ROW", "STATEMENT"])
    {
        return None;
    }
    if next_kw.eq_ignore_ascii_case("UPDATE") && matches_any_ci(last_tok, &["DO", "FOR", "ON"]) {
        return None;
    }
    if next_kw.eq_ignore_ascii_case("DELETE") && last_tok.eq_ignore_ascii_case("ON") {
        return None;
    }

    Some(after_first_blank)
}

fn is_top_level_statement_starter(word: &str) -> bool {
    matches_any_ci(
        word,
        &[
            "SELECT",
            "WITH",
            "INSERT",
            "UPDATE",
            "DELETE",
            "REPLACE",
            "CREATE",
            "ALTER",
            "DROP",
            "TRUNCATE",
            "SHOW",
            "DESCRIBE",
            "EXPLAIN",
            "USE",
            "CALL",
            "BEGIN",
            "START",
            "COMMIT",
            "ROLLBACK",
            "SAVEPOINT",
            "RELEASE",
            "GRANT",
            "REVOKE",
            "PRAGMA",
            "VACUUM",
            "ANALYZE",
            "MERGE",
            "COPY",
            "ATTACH",
            "DETACH",
        ],
    )
}

fn matches_any_ci(word: &str, candidates: &[&str]) -> bool {
    candidates.iter().any(|c| word.eq_ignore_ascii_case(c))
}

fn first_sql_keyword(s: &str, is_mysql: bool) -> Option<&str> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if bytes[i] == b'-' && bytes.get(i + 1) == Some(&b'-') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if is_mysql && bytes[i] == b'#' {
            i += 1;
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
            break;
        }
    }
    let start = i;
    if bytes
        .get(start)
        .is_none_or(|&b| !b.is_ascii_alphabetic() && b != b'_')
    {
        return None;
    }
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        i += 1;
    }
    s.get(start..i)
}

fn last_sql_token(s: &str, is_mysql: bool) -> Option<&str> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut last: Option<&str> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
        } else if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if is_mysql && b == b'#' {
            i += 1;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else if b == b'\'' || b == b'"' || (b == b'`' && is_mysql) {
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
            last = s.get(start..i);
        } else if b.is_ascii_alphanumeric() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            last = s.get(start..i);
        } else {
            let start = i;
            i += s[i..].chars().next().map_or(1, char::len_utf8);
            last = s.get(start..i);
        }
    }
    last
}

fn contains_keyword_ci(s: &str, kw: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\'' || b == b'"' || b == b'`' {
            let q = b;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == q {
                    i += 1;
                    if bytes.get(i) == Some(&q) {
                        i += 1;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if s.get(start..i).is_some_and(|w| w.eq_ignore_ascii_case(kw)) {
                return true;
            }
            continue;
        }
        i += 1;
    }
    false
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

    #[test]
    fn splits_blank_line_separated_queries_without_semicolons() {
        let sql =
            "SELECT * FROM branch LIMIT 10\n\nSELECT * FROM tr_saleshead LIMIT 10\n\nSHOW TABLES";
        let stmts = split_statements(sql, DialectId::MySql);
        assert_eq!(stmts.len(), 3);
        assert_eq!(stmts[0].sql, "SELECT * FROM branch LIMIT 10");
        assert_eq!(stmts[1].sql, "SELECT * FROM tr_saleshead LIMIT 10");
        assert_eq!(stmts[2].sql, "SHOW TABLES");

        // Caret on query 1 only picks query 1.
        let picked = statement_at_offset(sql, 10, DialectId::MySql).unwrap();
        assert_eq!(picked.sql, "SELECT * FROM branch LIMIT 10");
    }

    #[test]
    fn keeps_multiline_cte_union_and_insert_select_together_across_blank_lines() {
        let cte = "WITH active_branches AS (\n  SELECT id FROM branch\n)\n\nSELECT * FROM active_branches";
        assert_eq!(split_statements(cte, DialectId::MySql).len(), 1);

        let union_q = "SELECT id FROM branch\nUNION ALL\n\nSELECT id FROM tr_saleshead";
        assert_eq!(split_statements(union_q, DialectId::MySql).len(), 1);

        let ins = "INSERT INTO archive (id)\n\nSELECT id FROM branch";
        assert_eq!(split_statements(ins, DialectId::MySql).len(), 1);

        let upd = "UPDATE branch\n\nSET active = 1\nWHERE id = 1";
        assert_eq!(split_statements(upd, DialectId::MySql).len(), 1);
    }

    #[test]
    fn detects_subquery_and_outer_statement_candidates_at_caret() {
        let sql = "SELECT *\nFROM (\n  SELECT id, branchName FROM branch WHERE active = 1\n) sub\nLIMIT 20;";
        let inner_pos = sql.find("branchName").unwrap();
        let cands = execution_candidates_at_offset(sql, inner_pos, DialectId::MySql);
        assert_eq!(cands.len(), 2);
        assert!(cands[0].is_subquery);
        assert_eq!(
            cands[0].sql,
            "SELECT id, branchName FROM branch WHERE active = 1"
        );
        assert!(!cands[1].is_subquery);
        assert!(cands[1].sql.starts_with("SELECT *"));

        // Outside the subquery (on LIMIT 20) only the outer statement is offered.
        let outer_pos = sql.find("LIMIT 20").unwrap();
        let outer_cands = execution_candidates_at_offset(sql, outer_pos, DialectId::MySql);
        assert_eq!(outer_cands.len(), 1);
        assert!(!outer_cands[0].is_subquery);
    }
}
