//! Secret redaction filter applied to logs, audit streams, and crash dumps.

use regex::Regex;
use std::sync::LazyLock;

static URL_CREDS_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)([a-z][a-z0-9+.\-]*://[^:@/\s]+:)([^@/\s]+)(@)").ok());

static KV_SECRET_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b(password|passwd|pwd|secret|api[_\-]?key|access[_\-]?token|refresh[_\-]?token|pgpassword|mysql_pwd|token)(\s*[=:]\s*)(?:"[^"]*"|'[^']*'|[^\s,;&]+)"#,
    )
    .ok()
});

static BEARER_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)\b(Bearer\s+)[A-Za-z0-9\-._~+/]+=*").ok());

/// Scrubs credentials, bearer tokens, and URL passwords from arbitrary text.
///
/// Safe to invoke on every log line, error message, and diagnostic export.
#[must_use]
pub fn redact_secrets(input: &str) -> String {
    let mut out = input.to_string();

    if let Some(re) = URL_CREDS_RE.as_ref() {
        out = re.replace_all(&out, "${1}[REDACTED]${3}").into_owned();
    }
    if let Some(re) = BEARER_RE.as_ref() {
        out = re.replace_all(&out, "${1}[REDACTED]").into_owned();
    }
    if let Some(re) = KV_SECRET_RE.as_ref() {
        out = re.replace_all(&out, "${1}${2}[REDACTED]").into_owned();
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_urls_kv_and_bearer_tokens() {
        let raw = "connecting to postgres://admin:s3cr3t@db.internal:5432/prod";
        assert_eq!(
            redact_secrets(raw),
            "connecting to postgres://admin:[REDACTED]@db.internal:5432/prod"
        );

        let kv = r#"password="my secret!" api_key=sk-12345 PGPASSWORD=hunter2"#;
        let scrubbed = redact_secrets(kv);
        assert!(!scrubbed.contains("my secret!"));
        assert!(!scrubbed.contains("sk-12345"));
        assert!(!scrubbed.contains("hunter2"));
        assert!(scrubbed.contains("[REDACTED]"));

        let auth = "Authorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.abc.def";
        assert_eq!(redact_secrets(auth), "Authorization: Bearer [REDACTED]");
    }

    #[test]
    fn leaves_normal_sql_untouched() {
        let sql = "SELECT id, name FROM users WHERE active = true;";
        assert_eq!(redact_secrets(sql), sql);
    }
}
