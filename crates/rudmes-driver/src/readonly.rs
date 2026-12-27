//! Client-side Read-Only SQL guard rejecting mutating statements before I/O.

/// Returns `true` if `sql` appears to contain any data- or schema-mutating statement.
///
/// Strips line comments (`--`), block comments (`/* ... */`), and single-quoted
/// literals first so strings like `SELECT 'DROP TABLE users'` are not falsely blocked.
#[must_use]
pub fn is_mutating_sql(sql: &str) -> bool {
    let stripped = strip_comments_and_strings(sql);
    let mut tokens = stripped.split(|c: char| !c.is_alphanumeric() && c != '_');
    let first = loop {
        match tokens.next() {
            Some(t) if !t.is_empty() => break t.to_ascii_uppercase(),
            Some(_) => continue,
            None => return false,
        }
    };

    // Write-oriented CTEs (e.g. `WITH d AS (DELETE FROM ...) SELECT ...`) must also be caught.
    if first == "WITH" {
        return stripped
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|t| {
                matches!(
                    t.to_ascii_uppercase().as_str(),
                    "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "REPLACE"
                )
            });
    }

    if first == "PRAGMA" {
        return stripped.contains('=');
    }

    matches!(
        first.as_str(),
        "INSERT"
            | "UPDATE"
            | "DELETE"
            | "DROP"
            | "TRUNCATE"
            | "ALTER"
            | "CREATE"
            | "REPLACE"
            | "MERGE"
            | "GRANT"
            | "REVOKE"
            | "VACUUM"
            | "REINDEX"
            | "LOCK"
            | "CALL"
            | "DO"
            | "COPY"
            | "ATTACH"
            | "DETACH"
            | "RENAME"
            | "COMMENT"
            | "ANALYZE"
    )
}

fn strip_comments_and_strings(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        // Line comment `-- ... \n`
        if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            out.push(' ');
            continue;
        }
        // Block comment `/* ... */`
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push(' ');
            continue;
        }
        // Single-quoted string literal `'...'`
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
            out.push(' ');
            continue;
        }
        out.push(b as char);
        i += 1;
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_reads_and_ignores_strings_or_comments() {
        assert!(!is_mutating_sql("SELECT * FROM users"));
        assert!(!is_mutating_sql(
            "/* DELETE */ SELECT 'DROP TABLE x' AS msg"
        ));
        assert!(!is_mutating_sql("-- UPDATE users\nEXPLAIN SELECT 1"));
        assert!(!is_mutating_sql("PRAGMA table_info('users')"));
    }

    #[test]
    fn blocks_mutating_statements_and_write_ctes() {
        assert!(is_mutating_sql("DELETE FROM users WHERE id = 1"));
        assert!(is_mutating_sql("  update users set a = 1"));
        assert!(is_mutating_sql("DROP TABLE users"));
        assert!(is_mutating_sql("PRAGMA foreign_keys = OFF"));
        assert!(is_mutating_sql(
            "WITH x AS (DELETE FROM logs RETURNING *) SELECT * FROM x"
        ));
    }
}
