//! Quick-Fix & Structural SQL Intentions (`Alt+Enter`, `P4-09`, `P4-10`).

use crate::scope::resolve_scope;
use rudmes_core::{DataSourceId, DialectId, quote_ident};
use rudmes_storage::CatalogStore;

/// Converts `UPDATE t SET ... WHERE cond` or `DELETE FROM t WHERE cond`
/// into a safe `SELECT * FROM t WHERE cond` preview (`PreviewDmlAsSelect`).
#[must_use]
pub fn preview_dml_as_select(sql: &str) -> Option<String> {
    let trimmed = sql.trim().trim_end_matches(';').trim();
    let upper = trimmed.to_ascii_uppercase();
    if upper.starts_with("DELETE FROM ") {
        return Some(format!(
            "SELECT * FROM {};",
            &trimmed["DELETE FROM ".len()..]
        ));
    }
    if upper.starts_with("UPDATE ") {
        let after_update = &trimmed["UPDATE ".len()..];
        let set_pos = after_update.to_ascii_uppercase().find(" SET ")?;
        let table = after_update[..set_pos].trim();
        let rest = &after_update[set_pos + 5..];
        let where_clause = rest
            .to_ascii_uppercase()
            .find(" WHERE ")
            .map(|idx| rest[idx..].trim());
        return match where_clause {
            Some(w) => Some(format!("SELECT * FROM {table} {w};")),
            None => Some(format!("SELECT * FROM {table};")),
        };
    }
    None
}

/// Expands `SELECT *` into an explicit column list from `CatalogStore` (`ExpandColumnList`).
#[must_use]
pub fn expand_column_list(
    sql: &str,
    catalog: &CatalogStore,
    ds_id: DataSourceId,
) -> Option<String> {
    let star_pos = sql.find('*')?;
    let upper = sql.to_ascii_uppercase();
    let sel_pos = upper.find("SELECT")?;
    if star_pos < sel_pos {
        return None;
    }
    let scope = resolve_scope(sql);
    let mut cols = Vec::new();
    let multi = scope.bindings.len() > 1;
    for b in &scope.bindings {
        if b.is_cte {
            continue;
        }
        let objs = catalog
            .list_objects(ds_id, b.schema.as_deref(), Some(&b.table), 10)
            .ok()?;
        let obj = objs
            .into_iter()
            .find(|o| o.name.eq_ignore_ascii_case(&b.table))?;
        let detail = catalog.get_table_detail(obj.id).ok()??;
        let prefix = b.alias.as_deref().unwrap_or(&b.table);
        for c in detail.columns {
            if multi {
                cols.push(format!("{prefix}.{}", c.name));
            } else {
                cols.push(c.name);
            }
        }
    }
    if cols.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(sql.len() + cols.len() * 12);
    out.push_str(&sql[..star_pos]);
    out.push_str(&cols.join(", "));
    out.push_str(&sql[star_pos + 1..]);
    Some(out)
}

/// Quotes an identifier using dialect-aware escaping (`QuoteIdentifier`).
#[must_use]
pub fn quote_identifier_fix(dialect: DialectId, ident: &str) -> String {
    quote_ident(
        dialect,
        ident.trim_matches(|c| matches!(c, '"' | '`' | '[' | ']')),
    )
}

/// Removes outer quotes from an identifier (`UnquoteIdentifier`).
#[must_use]
pub fn unquote_identifier_fix(ident: &str) -> String {
    ident
        .trim_matches(|c| matches!(c, '"' | '`' | '[' | ']'))
        .to_string()
}

/// Flips a binary equality/comparison expression (`a = b` → `b = a`).
#[must_use]
pub fn flip_expression(expr: &str) -> Option<String> {
    for (op, flipped) in [
        ("<=", ">="),
        (">=", "<="),
        ("<>", "<>"),
        ("!=", "!="),
        ("=", "="),
        ("<", ">"),
        (">", "<"),
    ] {
        if let Some((lhs, rhs)) = expr.split_once(op) {
            return Some(format!("{} {flipped} {}", rhs.trim(), lhs.trim()));
        }
    }
    None
}

/// Converts `col = 'a' OR col = 'b'` into `col IN ('a', 'b')`.
#[must_use]
pub fn convert_equality_to_in(expr: &str) -> Option<String> {
    let parts: Vec<&str> = expr.split(" OR ").collect();
    if parts.len() < 2 {
        return None;
    }
    let mut col: Option<&str> = None;
    let mut vals = Vec::new();
    for p in parts {
        let (lhs, rhs) = p.split_once('=')?;
        let l = lhs.trim();
        let r = rhs.trim();
        if let Some(prev) = col {
            if !prev.eq_ignore_ascii_case(l) {
                return None;
            }
        } else {
            col = Some(l);
        }
        vals.push(r);
    }
    col.map(|c| format!("{c} IN ({})", vals.join(", ")))
}

/// Converts `col IN (a, b)` into `col = a OR col = b`.
#[must_use]
pub fn convert_in_to_equality(expr: &str) -> Option<String> {
    let upper = expr.to_ascii_uppercase();
    let idx = upper.find(" IN (")?;
    let col = expr[..idx].trim();
    let rest = expr[idx + 5..].trim_end().strip_suffix(')')?;
    let parts: Vec<String> = rest
        .split(',')
        .map(|v| format!("{col} = {}", v.trim()))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" OR "))
}

/// Converts `col BETWEEN a AND b` into `col >= a AND col <= b`.
#[must_use]
pub fn convert_between_to_comparison(expr: &str) -> Option<String> {
    let upper = expr.to_ascii_uppercase();
    let b_idx = upper.find(" BETWEEN ")?;
    let col = expr[..b_idx].trim();
    let rhs = &expr[b_idx + 9..];
    let a_idx = rhs.to_ascii_uppercase().find(" AND ")?;
    let low = rhs[..a_idx].trim();
    let high = rhs[a_idx + 5..].trim();
    Some(format!("{col} >= {low} AND {col} <= {high}"))
}

/// Wraps a `SELECT` statement into a named CTE (`ExtractCte`).
#[must_use]
pub fn extract_cte(sql: &str, cte_name: &str) -> String {
    let body = sql.trim().trim_end_matches(';');
    format!("WITH {cte_name} AS (\n    {body}\n)\nSELECT *\nFROM {cte_name};")
}

/// Replaces `SELECT DISTINCT a, b FROM t` with `SELECT a, b FROM t GROUP BY a, b`.
#[must_use]
pub fn replace_distinct_with_group_by(sql: &str) -> Option<String> {
    let trimmed = sql.trim().trim_end_matches(';');
    let upper = trimmed.to_ascii_uppercase();
    let d_idx = upper.find("SELECT DISTINCT ")?;
    let after_start = d_idx + "SELECT DISTINCT ".len();
    let after = trimmed.get(after_start..)?;
    let rel_from = after.to_ascii_uppercase().find(" FROM ")?;
    let cols = after.get(..rel_from)?.trim();
    if cols.is_empty() {
        return None;
    }
    let tail = after.get(rel_from..)?;
    Some(format!("SELECT {cols}{tail} GROUP BY {cols};"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_dml_and_expressions_cleanly() {
        assert_eq!(
            preview_dml_as_select("DELETE FROM orders WHERE id = 5;").as_deref(),
            Some("SELECT * FROM orders WHERE id = 5;")
        );
        assert_eq!(
            preview_dml_as_select("UPDATE users SET active = false WHERE id > 10;").as_deref(),
            Some("SELECT * FROM users WHERE id > 10;")
        );
        assert_eq!(flip_expression("a < b").as_deref(), Some("b > a"));
        assert_eq!(
            convert_equality_to_in("status = 'a' OR status = 'b'").as_deref(),
            Some("status IN ('a', 'b')")
        );
        assert_eq!(
            convert_in_to_equality("status IN ('a', 'b')").as_deref(),
            Some("status = 'a' OR status = 'b'")
        );
        assert_eq!(
            convert_between_to_comparison("age BETWEEN 18 AND 65").as_deref(),
            Some("age >= 18 AND age <= 65")
        );
        assert_eq!(
            replace_distinct_with_group_by("SELECT DISTINCT city, country FROM users;").as_deref(),
            Some("SELECT city, country FROM users GROUP BY city, country;")
        );
        // Subquery where outer FROM precedes inner SELECT DISTINCT must never panic.
        assert_eq!(
            replace_distinct_with_group_by("SELECT * FROM (SELECT DISTINCT id FROM users) sub;")
                .as_deref(),
            Some("SELECT id FROM users) sub GROUP BY id;")
        );
        assert_eq!(
            replace_distinct_with_group_by("SELECT * FROM (SELECT DISTINCT  FROM t)"),
            None
        );
    }
}
