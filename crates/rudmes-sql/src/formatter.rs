//! Configurable dialect-aware SQL Formatter (`Cmd+Alt+L` / `Cmd+Shift+Enter`, `P4-11`).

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
    "NATURAL",
    "STRAIGHT_JOIN",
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
    "RETURNING",
];

/// Keywords after which an opening parenthesis `(` is a grouping/subquery/clause construct
/// and therefore SHOULD have a separating space (e.g. `AND (x OR y)`, `IN (1, 2)`, `VALUES (1)`).
/// Words NOT in this list (e.g. `date`, `now`, `count`, `coalesce`, `varchar`, `left`, `right`)
/// are function/type names and MUST NOT have a space before `(` (crucial in MySQL where
/// `date (ts)` or `now ()` triggers a syntax error when `IGNORE_SPACE` is off).
const SPACE_BEFORE_PAREN_KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "WHERE",
    "AND",
    "OR",
    "NOT",
    "IN",
    "EXISTS",
    "VALUES",
    "ON",
    "HAVING",
    "WHEN",
    "THEN",
    "ELSE",
    "CASE",
    "AS",
    "BY",
    "INTO",
    "SET",
    "JOIN",
    "USING",
    "UNION",
    "INTERSECT",
    "EXCEPT",
    "OVER",
    "PARTITION",
    "WINDOW",
    "FILTER",
    "WITH",
    "CHECK",
    "DEFAULT",
    "LIKE",
    "ILIKE",
    "BETWEEN",
    "IS",
    "ALL",
    "ANY",
    "SOME",
    "DISTINCT",
    "CONSTRAINT",
    "PRIMARY",
    "FOREIGN",
    "UNIQUE",
    "REFERENCES",
    "KEY",
    "TABLE",
    "VIEW",
    "INDEX",
    "CREATE",
    "ALTER",
    "ADD",
    "RETURNING",
    "RETURNS",
    "RETURN",
    "DO",
];

/// Keywords that precede a target object identifier before a column-list parenthesis
/// (e.g. `CREATE TABLE users (`, `INSERT INTO orders (`).
const TARGET_IDENT_INTRODUCERS: &[&str] =
    &["TABLE", "INTO", "INDEX", "VIEW", "REFERENCES", "CONSTRAINT"];

/// Additional SQL statement/clause keywords formatted in uppercase beyond `scope::is_sql_keyword`.
fn is_format_keyword(raw: &str) -> bool {
    if is_sql_keyword(raw) {
        return true;
    }
    matches!(
        raw.to_ascii_uppercase().as_str(),
        "USE"
            | "SHOW"
            | "DESCRIBE"
            | "EXPLAIN"
            | "ANALYZE"
            | "RECURSIVE"
            | "RETURNING"
            | "ILIKE"
            | "SIMILAR"
            | "OVER"
            | "PARTITION"
            | "WINDOW"
            | "FILTER"
            | "PRIMARY"
            | "FOREIGN"
            | "KEY"
            | "REFERENCES"
            | "CONSTRAINT"
            | "UNIQUE"
            | "CHECK"
            | "DEFAULT"
            | "TRUNCATE"
            | "BEGIN"
            | "COMMIT"
            | "ROLLBACK"
            | "START"
            | "TRANSACTION"
            | "DATABASE"
            | "SCHEMA"
            | "INTERSECT"
            | "EXCEPT"
            | "NATURAL"
            | "STRAIGHT_JOIN"
            | "ANY"
            | "SOME"
            | "FETCH"
            | "NEXT"
            | "ROWS"
            | "ONLY"
            | "FOR"
            | "ESCAPE"
            | "REGEXP"
            | "RLIKE"
            | "NULLS"
            | "FIRST"
            | "LAST"
            | "DO"
            | "NOTHING"
            | "CONFLICT"
            | "DUPLICATE"
            | "IGNORE"
            | "IF"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokKind {
    LineComment,
    BlockComment,
    Quoted,
    Number,
    BindParam,
    Word,
    Operator,
    Comma,
    Semicolon,
    Dot,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Other,
}

#[derive(Debug, Clone)]
struct Tok<'a> {
    kind: TokKind,
    text: &'a str,
}

fn tokenize_sql(sql: &str) -> Vec<Tok<'_>> {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }

        // Line comment (`-- ...`)
        if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            let start = i;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            tokens.push(Tok {
                kind: TokKind::LineComment,
                text: &sql[start..i],
            });
            continue;
        }

        // Block comment (`/* ... */`)
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let start = i;
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            tokens.push(Tok {
                kind: TokKind::BlockComment,
                text: &sql[start..i],
            });
            continue;
        }

        // Single/double/backtick quoted literals & identifiers (supports `''` and `\'` escapes)
        if b == b'\'' || b == b'"' || b == b'`' {
            let start = i;
            let q = b;
            i += 1;
            while i < bytes.len() {
                if q != b'`' && bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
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
            tokens.push(Tok {
                kind: TokKind::Quoted,
                text: &sql[start..i],
            });
            continue;
        }

        // PostgreSQL dollar-quoted literal (`$$...$$`) or positional bind param (`$1`)
        if b == b'$' {
            if bytes.get(i + 1) == Some(&b'$') {
                let start = i;
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'$' && bytes[i + 1] == b'$') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                tokens.push(Tok {
                    kind: TokKind::Quoted,
                    text: &sql[start..i],
                });
                continue;
            }
            if bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
                let start = i;
                i += 2;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                tokens.push(Tok {
                    kind: TokKind::BindParam,
                    text: &sql[start..i],
                });
                continue;
            }
        }

        // Numeric literal (`123`, `12.50`, `1e-5`, `0x1F`)
        if b.is_ascii_digit() {
            let start = i;
            if b == b'0' && matches!(bytes.get(i + 1), Some(b'x' | b'X')) {
                i += 2;
                while i < bytes.len() && bytes[i].is_ascii_hexdigit() {
                    i += 1;
                }
            } else {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if bytes.get(i) == Some(&b'.') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
                    i += 2;
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                if matches!(bytes.get(i), Some(b'e' | b'E')) {
                    let mut j = i + 1;
                    if matches!(bytes.get(j), Some(b'+' | b'-')) {
                        j += 1;
                    }
                    if bytes.get(j).is_some_and(u8::is_ascii_digit) {
                        i = j + 1;
                        while i < bytes.len() && bytes[i].is_ascii_digit() {
                            i += 1;
                        }
                    }
                }
            }
            tokens.push(Tok {
                kind: TokKind::Number,
                text: &sql[start..i],
            });
            continue;
        }

        // Multi-character operators (checked BEFORE single-char & bind-param prefixes like `:` / `@`)
        if i + 3 <= bytes.len() {
            let tri = &sql[i..i + 3];
            if matches!(tri, "->>" | "#>>" | "<=>") {
                tokens.push(Tok {
                    kind: TokKind::Operator,
                    text: tri,
                });
                i += 3;
                continue;
            }
        }
        if i + 2 <= bytes.len() {
            let duo = &sql[i..i + 2];
            if matches!(
                duo,
                "!=" | "<>"
                    | "<="
                    | ">="
                    | "||"
                    | "&&"
                    | "::"
                    | "->"
                    | "#>"
                    | ":="
                    | "<<"
                    | ">>"
                    | "@>"
                    | "<@"
                    | "?&"
                    | "?|"
                    | "~*"
                    | "!~"
            ) {
                tokens.push(Tok {
                    kind: TokKind::Operator,
                    text: duo,
                });
                i += 2;
                continue;
            }
        }

        // Named bind params & variables (`:name`, `@var`, `@@sys_var`, `?`)
        if b == b':'
            && bytes
                .get(i + 1)
                .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
        {
            let start = i;
            i += 2;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            tokens.push(Tok {
                kind: TokKind::BindParam,
                text: &sql[start..i],
            });
            continue;
        }
        if b == b'@' {
            let next = bytes.get(i + 1).copied();
            if next == Some(b'@') || next.is_some_and(|c| c.is_ascii_alphabetic() || c == b'_') {
                let start = i;
                i += if next == Some(b'@') { 2 } else { 1 };
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                tokens.push(Tok {
                    kind: TokKind::BindParam,
                    text: &sql[start..i],
                });
                continue;
            }
        }
        if b == b'?' {
            tokens.push(Tok {
                kind: TokKind::BindParam,
                text: &sql[i..i + 1],
            });
            i += 1;
            continue;
        }

        // Word / identifier / keyword
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
            {
                i += 1;
            }
            tokens.push(Tok {
                kind: TokKind::Word,
                text: &sql[start..i],
            });
            continue;
        }

        // Single-char punctuation / operator
        let ch = sql[i..].chars().next().unwrap_or(' ');
        let len = ch.len_utf8();
        let text = &sql[i..i + len];
        let kind = match ch {
            ',' => TokKind::Comma,
            ';' => TokKind::Semicolon,
            '.' => TokKind::Dot,
            '(' => TokKind::LParen,
            ')' => TokKind::RParen,
            '[' => TokKind::LBracket,
            ']' => TokKind::RBracket,
            '=' | '<' | '>' | '+' | '-' | '*' | '/' | '%' | '^' | '~' | '!' | '&' | '|' => {
                TokKind::Operator
            }
            _ => TokKind::Other,
        };
        tokens.push(Tok { kind, text });
        i += len;
    }

    tokens
}

fn is_tight_operator(op: &str) -> bool {
    matches!(op, "::" | "->" | "->>" | "#>" | "#>>")
}

fn is_unary_context(prev_kind: Option<TokKind>, prev_word_upper: Option<&str>) -> bool {
    match prev_kind {
        None
        | Some(
            TokKind::LParen
            | TokKind::LBracket
            | TokKind::Comma
            | TokKind::Semicolon
            | TokKind::Operator,
        ) => true,
        Some(TokKind::Word) => matches!(
            prev_word_upper,
            Some(
                "SELECT"
                    | "WHERE"
                    | "AND"
                    | "OR"
                    | "NOT"
                    | "ON"
                    | "HAVING"
                    | "WHEN"
                    | "THEN"
                    | "ELSE"
                    | "CASE"
                    | "RETURN"
                    | "RETURNING"
                    | "VALUES"
                    | "SET"
                    | "LIMIT"
                    | "OFFSET"
                    | "IN"
                    | "BETWEEN"
                    | "LIKE"
                    | "ILIKE"
                    | "IS"
                    | "AS"
                    | "BY"
            )
        ),
        _ => false,
    }
}

/// Formats a SQL script while preserving string literals, comments, quoted identifiers,
/// function calls (`date(timestamp)` without MySQL-breaking spaces), multi-character
/// operators (`!=`, `<=`, `>=`, `::`, `->>`), numbers, and bind parameters.
#[must_use]
pub fn format_sql(sql: &str, opts: &FormatOptions) -> String {
    let tokens = tokenize_sql(sql);
    let mut out = String::with_capacity(sql.len() + 32);
    let indent = " ".repeat(opts.indent_width);

    let mut need_space = false;
    let mut paren_depth = 0usize;
    let mut prev_kind: Option<TokKind> = None;
    let mut prev_word_upper: Option<String> = None;
    let mut prev_prev_word_upper: Option<String> = None;

    for idx in 0..tokens.len() {
        let tok = &tokens[idx];
        let next = tokens.get(idx + 1);

        match tok.kind {
            TokKind::LineComment => {
                if need_space && !out.is_empty() && !out.ends_with('\n') {
                    out.push(' ');
                }
                out.push_str(tok.text);
                out.push('\n');
                need_space = false;
            }
            TokKind::BlockComment => {
                if need_space && !out.is_empty() && !out.ends_with('\n') && !out.ends_with('(') {
                    out.push(' ');
                }
                out.push_str(tok.text);
                need_space = true;
            }
            TokKind::Quoted | TokKind::Number | TokKind::BindParam => {
                if need_space && !out.ends_with('.') && !out.ends_with('(') && !out.ends_with('[') {
                    out.push(' ');
                }
                out.push_str(tok.text);
                need_space = true;
                prev_prev_word_upper = prev_word_upper.take();
                prev_kind = Some(tok.kind);
            }
            TokKind::Word => {
                let upper = tok.text.to_ascii_uppercase();
                let after_dot = prev_kind == Some(TokKind::Dot);
                let next_is_lparen = next.is_some_and(|t| t.kind == TokKind::LParen);
                let is_function_call =
                    next_is_lparen && !SPACE_BEFORE_PAREN_KEYWORDS.contains(&upper.as_str());

                let prev_w = prev_word_upper.as_deref();
                let continues_join = upper == "JOIN"
                    && matches!(
                        prev_w,
                        Some("LEFT" | "RIGHT" | "INNER" | "FULL" | "CROSS" | "OUTER" | "NATURAL")
                    );
                let continues_natural =
                    matches!(upper.as_str(), "LEFT" | "RIGHT" | "INNER" | "FULL")
                        && prev_w == Some("NATURAL");
                let continues_delete_from = upper == "FROM" && prev_w == Some("DELETE");

                let is_major = opts.newline_before_clauses
                    && paren_depth == 0
                    && !after_dot
                    && !is_function_call
                    && !continues_join
                    && !continues_natural
                    && !continues_delete_from
                    && MAJOR_CLAUSES.contains(&upper.as_str())
                    && !out.is_empty()
                    && !out.ends_with('\n');

                if is_major {
                    out.push('\n');
                    if matches!(
                        upper.as_str(),
                        "JOIN"
                            | "LEFT"
                            | "RIGHT"
                            | "INNER"
                            | "FULL"
                            | "CROSS"
                            | "NATURAL"
                            | "STRAIGHT_JOIN"
                    ) {
                        out.push_str(&indent);
                    }
                } else if need_space && !after_dot && !out.ends_with('(') && !out.ends_with('[') {
                    out.push(' ');
                }

                if !after_dot && !is_function_call && is_format_keyword(tok.text) {
                    if opts.uppercase_keywords {
                        out.push_str(&upper);
                    } else {
                        out.push_str(&tok.text.to_ascii_lowercase());
                    }
                } else {
                    out.push_str(tok.text);
                }

                need_space = true;
                prev_prev_word_upper = prev_word_upper.replace(upper);
                prev_kind = Some(TokKind::Word);
            }
            TokKind::Comma => {
                if opts.leading_comma {
                    out.push('\n');
                    out.push_str(&indent);
                    out.push_str(", ");
                    need_space = false;
                } else {
                    out.push(',');
                    need_space = true;
                }
                prev_kind = Some(TokKind::Comma);
            }
            TokKind::Semicolon => {
                out.push(';');
                if next.is_some() {
                    out.push('\n');
                }
                need_space = false;
                prev_prev_word_upper = None;
                prev_word_upper = None;
                prev_kind = Some(TokKind::Semicolon);
            }
            TokKind::Dot => {
                out.push('.');
                need_space = false;
                prev_kind = Some(TokKind::Dot);
            }
            TokKind::LParen => {
                let space_before = if out.is_empty()
                    || out.ends_with('\n')
                    || out.ends_with('(')
                    || out.ends_with('[')
                    || !need_space
                {
                    false
                } else {
                    match prev_kind {
                        Some(TokKind::Word) => {
                            let prev_is_kw = prev_word_upper
                                .as_deref()
                                .is_some_and(|w| SPACE_BEFORE_PAREN_KEYWORDS.contains(&w));
                            let target_ident = prev_prev_word_upper
                                .as_deref()
                                .is_some_and(|w| TARGET_IDENT_INTRODUCERS.contains(&w));
                            prev_is_kw || target_ident
                        }
                        Some(TokKind::Quoted) => prev_prev_word_upper
                            .as_deref()
                            .is_some_and(|w| TARGET_IDENT_INTRODUCERS.contains(&w)),
                        _ => true,
                    }
                };
                if space_before {
                    out.push(' ');
                }
                out.push('(');
                paren_depth += 1;
                need_space = false;
                prev_kind = Some(TokKind::LParen);
            }
            TokKind::RParen => {
                out.push(')');
                paren_depth = paren_depth.saturating_sub(1);
                need_space = true;
                prev_kind = Some(TokKind::RParen);
            }
            TokKind::LBracket => {
                let attach = matches!(
                    prev_kind,
                    Some(TokKind::Word | TokKind::Quoted | TokKind::RParen | TokKind::RBracket)
                );
                if !attach && need_space && !out.ends_with('(') {
                    out.push(' ');
                }
                out.push('[');
                paren_depth += 1;
                need_space = false;
                prev_kind = Some(TokKind::LBracket);
            }
            TokKind::RBracket => {
                out.push(']');
                paren_depth = paren_depth.saturating_sub(1);
                need_space = true;
                prev_kind = Some(TokKind::RBracket);
            }
            TokKind::Operator => {
                if is_tight_operator(tok.text) {
                    out.push_str(tok.text);
                    need_space = false;
                } else if tok.text == "*"
                    && matches!(prev_kind, Some(TokKind::Dot | TokKind::LParen))
                {
                    out.push('*');
                    need_space = prev_kind != Some(TokKind::LParen);
                } else if matches!(tok.text, "-" | "+" | "~" | "!")
                    && is_unary_context(prev_kind, prev_word_upper.as_deref())
                {
                    if need_space && !out.ends_with('(') && !out.ends_with('[') {
                        out.push(' ');
                    }
                    out.push_str(tok.text);
                    need_space = false;
                } else {
                    if need_space && !out.ends_with('(') && !out.ends_with('[') {
                        out.push(' ');
                    }
                    out.push_str(tok.text);
                    need_space = true;
                }
                prev_kind = Some(TokKind::Operator);
            }
            TokKind::Other => {
                if need_space && !out.ends_with('(') && !out.ends_with('[') {
                    out.push(' ');
                }
                out.push_str(tok.text);
                need_space = true;
                prev_kind = Some(TokKind::Other);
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

    #[test]
    fn keeps_mysql_functions_tight_without_breaking_space_before_paren() {
        let raw = "use esb_disbursement; select * from tr_disbursement where disbursementStatus = 'FAILED' and (date(timestamp) = date(now()) or bankCode = 'bca_syr') order by transferDate desc;";
        let formatted = format_sql(raw, &FormatOptions::default());
        assert_eq!(
            formatted,
            "USE esb_disbursement;\nSELECT *\nFROM tr_disbursement\nWHERE disbursementStatus = 'FAILED' AND (date(timestamp) = date(now()) OR bankCode = 'bca_syr')\nORDER BY transferDate DESC;"
        );

        // Also heals already-spaced `date (timestamp)` / `now ()` back to valid MySQL syntax.
        let broken = "use esb_disbursement;\nSELECT *\nFROM tr_disbursement\nWHERE disbursementStatus = 'FAILED' AND (date (timestamp) = date (now ()) OR bankCode = 'bca_syr')\nORDER BY transferDate DESC;";
        assert_eq!(format_sql(broken, &FormatOptions::default()), formatted);
    }

    #[test]
    fn preserves_operators_numbers_casts_params_and_nested_functions() {
        let raw = "select u.id, u.order, count(*), left(u.name, 3), payload->>'code', amount::numeric from users u where u.id != 12345 and u.price >= 12.50 and u.delta = -5 and u.tenant = :tenant_id and extract(day from u.created_at) <= 7;";
        let formatted = format_sql(raw, &FormatOptions::default());
        assert_eq!(
            formatted,
            "SELECT u.id, u.order, count(*), left(u.name, 3), payload->>'code', amount::numeric\nFROM users u\nWHERE u.id != 12345 AND u.price >= 12.50 AND u.delta = -5 AND u.tenant = :tenant_id AND extract(day FROM u.created_at) <= 7;"
        );
    }

    #[test]
    fn formats_ddl_dml_joins_and_escaped_quotes_cleanly() {
        let ins = "insert into orders (id, total) values (1, 99.50);";
        assert_eq!(
            format_sql(ins, &FormatOptions::default()),
            "INSERT INTO orders (id, total)\nVALUES (1, 99.50);"
        );

        let del = "delete from logs where id < 100 and note = 'it\\'s ok';";
        assert_eq!(
            format_sql(del, &FormatOptions::default()),
            "DELETE FROM logs\nWHERE id < 100 AND note = 'it\\'s ok';"
        );

        let join = "select a.* from a left outer join b on a.id = b.a_id;";
        assert_eq!(
            format_sql(join, &FormatOptions::default()),
            "SELECT a.*\nFROM a\n    LEFT OUTER JOIN b ON a.id = b.a_id;"
        );
    }
}
