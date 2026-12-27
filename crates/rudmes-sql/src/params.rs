//! Parameterized query extractor and safe positional binder (`P2-05`).
//!
//! Detects `:name` (ignoring PostgreSQL `::type` casts), `${var}`, `$1`, and `?`
//! strictly outside string literals, quoted identifiers, and comments.

use rudmes_core::{DialectId, SqlValue};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Syntax family of an extracted SQL parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParamKind {
    NamedColon,
    NamedBrace,
    PositionalDollar,
    PositionalQuestion,
}

/// Unique parameter discovered in a SQL statement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SqlParam {
    pub name: String,
    pub kind: ParamKind,
    pub first_offset: usize,
}

/// Extracts unique parameters in order of appearance outside strings & comments.
#[must_use]
pub fn extract_parameters(sql: &str) -> Vec<SqlParam> {
    let bytes = sql.as_bytes();
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut q_index = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        // Skip line comment
        if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Skip block comment
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        // Skip single/double-quoted literals
        if b == b'\'' || b == b'"' {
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

        // PostgreSQL cast `::type` — skip!
        if b == b':' && bytes.get(i + 1) == Some(&b':') {
            i += 2;
            continue;
        }

        // `:name`
        if b == b':'
            && let Some(next) = bytes.get(i + 1)
            && (next.is_ascii_alphabetic() || *next == b'_')
        {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            let name = sql[start..end].to_string();
            if seen.insert(name.clone()) {
                out.push(SqlParam {
                    name,
                    kind: ParamKind::NamedColon,
                    first_offset: i,
                });
            }
            i = end;
            continue;
        }

        // `${var}`
        if b == b'$'
            && bytes.get(i + 1) == Some(&b'{')
            && let Some(close_rel) = sql[i + 2..].find('}')
        {
            let name = sql[i + 2..i + 2 + close_rel].trim().to_string();
            if !name.is_empty() && seen.insert(name.clone()) {
                out.push(SqlParam {
                    name,
                    kind: ParamKind::NamedBrace,
                    first_offset: i,
                });
            }
            i = i + 2 + close_rel + 1;
            continue;
        }

        // `$1`, `$2`, ...
        if b == b'$'
            && let Some(next) = bytes.get(i + 1)
            && next.is_ascii_digit()
        {
            let start = i;
            let mut end = i + 1;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            let name = sql[start..end].to_string();
            if seen.insert(name.clone()) {
                out.push(SqlParam {
                    name,
                    kind: ParamKind::PositionalDollar,
                    first_offset: i,
                });
            }
            i = end;
            continue;
        }

        // `?`
        if b == b'?' {
            q_index += 1;
            let name = format!("?{q_index}");
            out.push(SqlParam {
                name,
                kind: ParamKind::PositionalQuestion,
                first_offset: i,
            });
            i += 1;
            continue;
        }

        i += sql[i..].chars().next().map_or(1, char::len_utf8);
    }

    out
}

/// Rewrites extracted parameters to dialect-native positional placeholders
/// (`$1` for Postgres, `?` for MySQL/SQLite) and builds the bound [`SqlValue`] vector.
///
/// **Zero string interpolation** of user values — always passed as bound params!
#[must_use]
pub fn bind_parameters(
    sql: &str,
    dialect: DialectId,
    values: &HashMap<String, String>,
) -> (String, Vec<SqlValue>) {
    let params = extract_parameters(sql);
    if params.is_empty() {
        return (sql.to_string(), Vec::new());
    }

    let is_pg = matches!(
        dialect,
        DialectId::PostgreSql
            | DialectId::CockroachDb
            | DialectId::Redshift
            | DialectId::Greenplum
            | DialectId::YugabyteDb
    );

    let mut rewritten = String::with_capacity(sql.len());
    let mut bound: Vec<SqlValue> = Vec::new();
    let mut name_to_slot: HashMap<String, usize> = HashMap::new();
    let mut q_index = 0usize;
    let bytes = sql.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            let start = i;
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            rewritten.push_str(&sql[start..i]);
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let start = i;
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            rewritten.push_str(&sql[start..i]);
            continue;
        }
        if b == b'\'' || b == b'"' {
            let q = b;
            let start = i;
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
            rewritten.push_str(&sql[start..i]);
            continue;
        }
        if b == b':' && bytes.get(i + 1) == Some(&b':') {
            rewritten.push_str("::");
            i += 2;
            continue;
        }
        if b == b':'
            && let Some(next) = bytes.get(i + 1)
            && (next.is_ascii_alphabetic() || *next == b'_')
        {
            let mut end = i + 1;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            let name = &sql[i + 1..end];
            push_placeholder(
                &mut rewritten,
                &mut bound,
                &mut name_to_slot,
                name,
                values.get(name).map(String::as_str).unwrap_or(""),
                is_pg,
            );
            i = end;
            continue;
        }
        if b == b'$'
            && bytes.get(i + 1) == Some(&b'{')
            && let Some(close_rel) = sql[i + 2..].find('}')
        {
            let name = sql[i + 2..i + 2 + close_rel].trim();
            push_placeholder(
                &mut rewritten,
                &mut bound,
                &mut name_to_slot,
                name,
                values.get(name).map(String::as_str).unwrap_or(""),
                is_pg,
            );
            i = i + 2 + close_rel + 1;
            continue;
        }
        if b == b'$'
            && let Some(next) = bytes.get(i + 1)
            && next.is_ascii_digit()
        {
            let mut end = i + 1;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            let name = &sql[i..end];
            push_placeholder(
                &mut rewritten,
                &mut bound,
                &mut name_to_slot,
                name,
                values.get(name).map(String::as_str).unwrap_or(""),
                is_pg,
            );
            i = end;
            continue;
        }
        if b == b'?' {
            q_index += 1;
            let name = format!("?{q_index}");
            let val = values.get(&name).map(String::as_str).unwrap_or("");
            bound.push(parse_param_value(val));
            if is_pg {
                rewritten.push_str(&format!("${}", bound.len()));
            } else {
                rewritten.push('?');
            }
            i += 1;
            continue;
        }

        let ch = sql[i..].chars().next().unwrap_or(' ');
        rewritten.push(ch);
        i += ch.len_utf8();
    }

    (rewritten, bound)
}

fn push_placeholder(
    out: &mut String,
    bound: &mut Vec<SqlValue>,
    slots: &mut HashMap<String, usize>,
    name: &str,
    raw_value: &str,
    is_pg: bool,
) {
    if is_pg {
        let slot = if let Some(&s) = slots.get(name) {
            s
        } else {
            bound.push(parse_param_value(raw_value));
            let s = bound.len();
            slots.insert(name.to_string(), s);
            s
        };
        out.push_str(&format!("${slot}"));
    } else {
        bound.push(parse_param_value(raw_value));
        out.push('?');
    }
}

fn parse_param_value(raw: &str) -> SqlValue {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("null") {
        SqlValue::Null
    } else if trimmed.eq_ignore_ascii_case("true") {
        SqlValue::Bool(true)
    } else if trimmed.eq_ignore_ascii_case("false") {
        SqlValue::Bool(false)
    } else if let Ok(n) = trimmed.parse::<i64>() {
        SqlValue::I64(n)
    } else if let Ok(x) = trimmed.parse::<f64>() {
        SqlValue::F64(x)
    } else {
        SqlValue::Text(raw.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_params_skipping_casts_strings_and_comments() {
        let sql = "
            -- ignore :commented
            SELECT id::text, ':not_a_param'
            FROM orders
            WHERE customer_id = :cust_id
              AND status = ${status}
              AND total > $1
              AND note <> ?
        ";
        let params = extract_parameters(sql);
        let names: Vec<&str> = params.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["cust_id", "status", "$1", "?1"]);
    }

    #[test]
    fn binds_named_params_safely_per_dialect() {
        let sql = "SELECT * FROM users WHERE id = :id OR manager_id = :id";
        let mut vals = HashMap::new();
        vals.insert("id".into(), "42".into());

        let (pg_sql, pg_bound) = bind_parameters(sql, DialectId::PostgreSql, &vals);
        assert_eq!(
            pg_sql,
            "SELECT * FROM users WHERE id = $1 OR manager_id = $1"
        );
        assert_eq!(pg_bound, vec![SqlValue::I64(42)]);

        let (sq_sql, sq_bound) = bind_parameters(sql, DialectId::Sqlite, &vals);
        assert_eq!(sq_sql, "SELECT * FROM users WHERE id = ? OR manager_id = ?");
        assert_eq!(sq_bound, vec![SqlValue::I64(42), SqlValue::I64(42)]);
    }
}
