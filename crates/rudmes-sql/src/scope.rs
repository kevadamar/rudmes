//! Error-tolerant SQL scope resolver, Go-to-Definition / Find Usages,
//! inline alias/CTE rename, and script Structure outline (`P4-01`, `P4-03`, `P4-04`, `P4-15`).

use crate::splitter::split_statements;
use rudmes_core::DialectId;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// One table or CTE binding extracted from `FROM` / `JOIN` / `WITH`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableBinding {
    pub schema: Option<String>,
    pub table: String,
    pub alias: Option<String>,
    pub is_cte: bool,
    pub start: usize,
    pub end: usize,
}

/// Extracted scope for the statement surrounding the caret (works on incomplete SQL!).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SqlScope {
    pub bindings: Vec<TableBinding>,
    pub ctes: Vec<(String, usize, usize)>,
}

impl SqlScope {
    /// Looks up the table binding matching an alias or table name (case-insensitive).
    #[must_use]
    pub fn resolve_alias(&self, name: &str) -> Option<&TableBinding> {
        self.bindings.iter().find(|b| {
            b.alias
                .as_deref()
                .is_some_and(|a| a.eq_ignore_ascii_case(name))
                || b.table.eq_ignore_ascii_case(name)
        })
    }
}

/// Structural outline entry shown in the `Structure` panel (`Cmd+7`, `P4-15`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutlineItem {
    pub kind: &'static str,
    pub name: String,
    pub line: u32,
    pub offset: usize,
}

/// Resolves `WITH` CTEs and `FROM` / `JOIN` table bindings even if SQL is incomplete.
#[must_use]
pub fn resolve_scope(sql: &str) -> SqlScope {
    let tokens = scan_sql_tokens(sql);
    let mut scope = SqlScope::default();
    let mut cte_names = HashSet::new();

    // Pass 1: find `WITH [RECURSIVE] cte_name AS (...)`
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i].eq_kw("WITH") {
            let mut j = i + 1;
            if tokens.get(j).is_some_and(|t| t.eq_kw("RECURSIVE")) {
                j += 1;
            }
            while j + 1 < tokens.len() {
                if is_ident_like(&tokens[j].text)
                    && (tokens[j + 1].eq_kw("AS") || tokens[j + 1].text == "(")
                {
                    let name = strip_quotes(&tokens[j].text);
                    cte_names.insert(name.to_ascii_lowercase());
                    scope.ctes.push((name, tokens[j].start, tokens[j].end));
                    // Advance to matching comma outside parens.
                    let mut depth = 0i32;
                    j += 1;
                    while j < tokens.len() {
                        if tokens[j].text == "(" {
                            depth += 1;
                        } else if tokens[j].text == ")" {
                            depth -= 1;
                            if depth <= 0 {
                                j += 1;
                                break;
                            }
                        }
                        j += 1;
                    }
                    if tokens.get(j).is_some_and(|t| t.text == ",") {
                        j += 1;
                        continue;
                    }
                }
                break;
            }
        }
        i += 1;
    }

    // Pass 2: scan `FROM` / `JOIN` / `UPDATE` / `INTO` table references + aliases.
    let mut k = 0;
    while k < tokens.len() {
        let kw = &tokens[k];
        let starts_table =
            kw.eq_kw("FROM") || kw.eq_kw("JOIN") || kw.eq_kw("UPDATE") || kw.eq_kw("INTO");
        if starts_table {
            k += 1;
            // Handle comma-separated tables after `FROM`.
            let allow_comma = kw.eq_kw("FROM");
            loop {
                if k >= tokens.len() {
                    break;
                }
                if tokens[k].text == "(" || is_clause_stopper(&tokens[k].text) {
                    break;
                }
                if !is_ident_like(&tokens[k].text) {
                    break;
                }
                let start = tokens[k].start;
                let mut schema = None;
                let mut table = strip_quotes(&tokens[k].text);
                let mut end = tokens[k].end;
                k += 1;

                if tokens.get(k).is_some_and(|t| t.text == ".")
                    && let Some(next) = tokens.get(k + 1)
                    && is_ident_like(&next.text)
                {
                    schema = Some(table);
                    table = strip_quotes(&next.text);
                    end = next.end;
                    k += 2;
                }

                let mut alias = None;
                if tokens.get(k).is_some_and(|t| t.eq_kw("AS"))
                    && let Some(a_tok) = tokens.get(k + 1)
                    && is_ident_like(&a_tok.text)
                {
                    alias = Some(strip_quotes(&a_tok.text));
                    k += 2;
                } else if let Some(a_tok) = tokens.get(k)
                    && is_ident_like(&a_tok.text)
                    && !is_clause_stopper(&a_tok.text)
                    && !is_sql_keyword(&a_tok.text)
                {
                    alias = Some(strip_quotes(&a_tok.text));
                    k += 1;
                }

                let is_cte = schema.is_none() && cte_names.contains(&table.to_ascii_lowercase());
                scope.bindings.push(TableBinding {
                    schema,
                    table,
                    alias,
                    is_cte,
                    start,
                    end,
                });

                if allow_comma && tokens.get(k).is_some_and(|t| t.text == ",") {
                    k += 1;
                    continue;
                }
                break;
            }
            continue;
        }
        k += 1;
    }

    scope
}

/// Finds the definition span of the identifier at `byte_offset` (`Cmd+B`, `P4-03`).
#[must_use]
pub fn goto_definition(sql: &str, byte_offset: usize) -> Option<(String, usize, usize)> {
    let tokens = scan_sql_tokens(sql);
    let target = tokens
        .iter()
        .find(|t| byte_offset >= t.start && byte_offset <= t.end && is_ident_like(&t.text))?;
    let name = strip_quotes(&target.text);
    let scope = resolve_scope(sql);
    if let Some((cte, s, e)) = scope
        .ctes
        .iter()
        .find(|(c, _, _)| c.eq_ignore_ascii_case(&name))
    {
        return Some((cte.clone(), *s, *e));
    }
    scope
        .resolve_alias(&name)
        .map(|b| (b.table.clone(), b.start, b.end))
}

/// Finds all non-string, non-comment identifier occurrences matching `symbol` (`Find Usages`, `P4-03`).
#[must_use]
pub fn find_usages(sql: &str, symbol: &str) -> Vec<(usize, usize)> {
    scan_sql_tokens(sql)
        .into_iter()
        .filter(|t| is_ident_like(&t.text) && strip_quotes(&t.text).eq_ignore_ascii_case(symbol))
        .map(|t| (t.start, t.end))
        .collect()
}

/// Safely renames an alias or CTE across all identifier occurrences in `sql` (`Shift+F6`, `P4-04`).
#[must_use]
pub fn rename_symbol(sql: &str, old_name: &str, new_name: &str) -> String {
    let hits = find_usages(sql, old_name);
    if hits.is_empty() {
        return sql.to_string();
    }
    let mut out = String::with_capacity(sql.len() + 16);
    let mut cursor = 0;
    for (start, end) in hits {
        if start >= cursor && end <= sql.len() {
            out.push_str(&sql[cursor..start]);
            out.push_str(new_name);
            cursor = end;
        }
    }
    out.push_str(&sql[cursor..]);
    out
}

/// Extracts structural outline items for `Cmd+7` Structure view (`P4-15`).
#[must_use]
pub fn extract_outline(sql: &str, dialect: DialectId) -> Vec<OutlineItem> {
    let mut items = Vec::new();
    for stmt in split_statements(sql, dialect) {
        let line = byte_to_line(sql, stmt.start_byte);
        let scope = resolve_scope(&stmt.sql);
        for (cte, rel_off, _) in scope.ctes {
            items.push(OutlineItem {
                kind: "CTE",
                name: cte,
                line: byte_to_line(sql, stmt.start_byte + rel_off),
                offset: stmt.start_byte + rel_off,
            });
        }
        let tokens = scan_sql_tokens(&stmt.sql);
        let first = tokens.first().map(|t| t.text.to_ascii_uppercase());
        if first.as_deref() == Some("CREATE") {
            let mut idx = 1;
            if tokens.get(idx).is_some_and(|t| t.eq_kw("OR"))
                && tokens.get(idx + 1).is_some_and(|t| t.eq_kw("REPLACE"))
            {
                idx += 2;
            }
            if tokens
                .get(idx)
                .is_some_and(|t| t.eq_kw("TEMP") || t.eq_kw("TEMPORARY"))
            {
                idx += 1;
            }
            if let (Some(kind_tok), Some(name_tok)) = (tokens.get(idx), tokens.get(idx + 1)) {
                let name = if name_tok.eq_kw("IF") {
                    tokens
                        .get(idx + 4)
                        .map_or_else(|| "?".into(), |t| strip_quotes(&t.text))
                } else {
                    strip_quotes(&name_tok.text)
                };
                items.push(OutlineItem {
                    kind: match kind_tok.text.to_ascii_uppercase().as_str() {
                        "TABLE" => "Table DDL",
                        "VIEW" => "View DDL",
                        "INDEX" => "Index DDL",
                        "FUNCTION" => "Function",
                        "PROCEDURE" => "Procedure",
                        "TRIGGER" => "Trigger",
                        _ => "DDL",
                    },
                    name,
                    line,
                    offset: stmt.start_byte,
                });
                continue;
            }
        }
        let summary = stmt
            .sql
            .split_whitespace()
            .take(4)
            .collect::<Vec<_>>()
            .join(" ");
        items.push(OutlineItem {
            kind: "Statement",
            name: summary,
            line,
            offset: stmt.start_byte,
        });
    }
    items
}

#[derive(Debug, Clone)]
pub(crate) struct SqlToken {
    pub text: String,
    pub start: usize,
    pub end: usize,
}

impl SqlToken {
    pub fn eq_kw(&self, kw: &str) -> bool {
        self.text.eq_ignore_ascii_case(kw)
    }
}

/// Scans SQL identifiers, keywords, and punctuation while skipping strings and comments.
pub(crate) fn scan_sql_tokens(sql: &str) -> Vec<SqlToken> {
    let bytes = sql.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment `--`
        if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment `/* ... */`
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        // Single-quoted string literal (skip content)
        if b == b'\'' {
            i += 1;
            while i < bytes.len() {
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
        // Quoted identifier `"..."`, `` `...` ``, `[...]`
        if b == b'"' || b == b'`' || b == b'[' {
            let close = if b == b'[' { b']' } else { b };
            let start = i;
            i += 1;
            while i < bytes.len() && bytes[i] != close {
                i += 1;
            }
            i = (i + 1).min(bytes.len());
            tokens.push(SqlToken {
                text: sql[start..i].to_string(),
                start,
                end: i,
            });
            continue;
        }
        // Identifier / keyword
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            tokens.push(SqlToken {
                text: sql[start..i].to_string(),
                start,
                end: i,
            });
            continue;
        }
        // Punctuation
        let start = i;
        let ch = sql[i..].chars().next().unwrap_or(' ');
        i += ch.len_utf8();
        tokens.push(SqlToken {
            text: ch.to_string(),
            start,
            end: i,
        });
    }
    tokens
}

pub(crate) fn is_ident_like(s: &str) -> bool {
    let first = s.as_bytes().first().copied();
    matches!(
        first,
        Some(b'a'..=b'z' | b'A'..=b'Z' | b'_' | b'"' | b'`' | b'[')
    )
}

pub(crate) fn strip_quotes(s: &str) -> String {
    s.trim_matches(|c| matches!(c, '"' | '`' | '[' | ']'))
        .to_string()
}

pub(crate) fn byte_to_line(sql: &str, offset: usize) -> u32 {
    let clamped = offset.min(sql.len());
    sql.as_bytes()[..clamped]
        .iter()
        .filter(|&&b| b == b'\n')
        .count() as u32
        + 1
}

fn is_clause_stopper(tok: &str) -> bool {
    matches!(
        tok.to_ascii_uppercase().as_str(),
        "WHERE"
            | "JOIN"
            | "INNER"
            | "LEFT"
            | "RIGHT"
            | "FULL"
            | "CROSS"
            | "NATURAL"
            | "ON"
            | "USING"
            | "GROUP"
            | "ORDER"
            | "HAVING"
            | "LIMIT"
            | "OFFSET"
            | "UNION"
            | "INTERSECT"
            | "EXCEPT"
            | "SET"
            | "VALUES"
            | "SELECT"
            | ";"
            | ")"
    )
}

pub(crate) fn is_sql_keyword(tok: &str) -> bool {
    matches!(
        tok.to_ascii_uppercase().as_str(),
        "SELECT"
            | "FROM"
            | "WHERE"
            | "JOIN"
            | "INNER"
            | "LEFT"
            | "RIGHT"
            | "FULL"
            | "OUTER"
            | "CROSS"
            | "ON"
            | "USING"
            | "AND"
            | "OR"
            | "NOT"
            | "AS"
            | "IN"
            | "IS"
            | "NULL"
            | "TRUE"
            | "FALSE"
            | "GROUP"
            | "BY"
            | "ORDER"
            | "ASC"
            | "DESC"
            | "HAVING"
            | "LIMIT"
            | "OFFSET"
            | "UNION"
            | "ALL"
            | "DISTINCT"
            | "WITH"
            | "INSERT"
            | "INTO"
            | "VALUES"
            | "UPDATE"
            | "SET"
            | "DELETE"
            | "CREATE"
            | "ALTER"
            | "DROP"
            | "TABLE"
            | "VIEW"
            | "INDEX"
            | "CASE"
            | "WHEN"
            | "THEN"
            | "ELSE"
            | "END"
            | "BETWEEN"
            | "LIKE"
            | "EXISTS"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_aliases_and_ctes_on_incomplete_sql() {
        let sql = "WITH active AS (SELECT id FROM accounts) SELECT u. FROM public.users u JOIN active a ON a.id = u.id";
        let scope = resolve_scope(sql);
        let u = scope.resolve_alias("u").unwrap();
        assert_eq!(u.schema.as_deref(), Some("public"));
        assert_eq!(u.table, "users");
        assert!(scope.ctes.iter().any(|(c, _, _)| c == "active"));

        let renamed = rename_symbol(
            "SELECT u.id, 'u.fake' FROM users u WHERE u.active = 1",
            "u",
            "usr",
        );
        assert_eq!(
            renamed,
            "SELECT usr.id, 'u.fake' FROM users usr WHERE usr.active = 1"
        );

        let outline = extract_outline(
            "WITH cte_x AS (SELECT 1) SELECT * FROM cte_x;\nCREATE TABLE items (id INT);",
            DialectId::PostgreSql,
        );
        assert!(outline.iter().any(|i| i.kind == "CTE" && i.name == "cte_x"));
        assert!(
            outline
                .iter()
                .any(|i| i.kind == "Table DDL" && i.name == "items")
        );
    }
}
