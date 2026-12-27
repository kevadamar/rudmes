//! Editor ↔ Explorer 2-Way Sync Helpers (`P2-15`).

/// Extracts the SQL identifier (or `schema.table`) under `byte_offset` in `sql`.
#[must_use]
pub fn identifier_at_offset(sql: &str, byte_offset: usize) -> Option<String> {
    if sql.is_empty() {
        return None;
    }
    let idx = byte_offset.min(sql.len().saturating_sub(1));
    let is_ident =
        |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '"' | '`' | '[' | ']');

    let mut start = idx;
    while start > 0 {
        let prev = sql[..start].chars().next_back()?;
        if is_ident(prev) {
            start -= prev.len_utf8();
        } else {
            break;
        }
    }

    let mut end = idx;
    for ch in sql[idx..].chars() {
        if is_ident(ch) {
            end += ch.len_utf8();
        } else {
            break;
        }
    }

    let raw = sql[start..end].trim();
    if raw.is_empty() {
        return None;
    }
    let cleaned = raw
        .split('.')
        .next_back()
        .unwrap_or(raw)
        .trim_matches(|c| matches!(c, '"' | '`' | '[' | ']'));
    (!cleaned.is_empty()).then(|| cleaned.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_table_name_at_caret() {
        let sql = "SELECT * FROM public.\"order_items\" WHERE id = 1";
        let pos = sql.find("order").unwrap_or(0) + 2;
        assert_eq!(
            identifier_at_offset(sql, pos).as_deref(),
            Some("order_items")
        );
        assert_eq!(identifier_at_offset("   ", 1), None);
    }
}
