//! Non-secret data source configuration and visual environment guards.
//!
//! Credentials (DB password, SSH passphrase, API tokens) are **never** stored
//! in [`DataSourceConfig`]. Only an opaque `secret_key_id` referencing the OS
//! Keychain entry is persisted (see `docs/04` §1.1).

use crate::DialectId;
use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

/// Stable unique identifier for a configured data source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DataSourceId(Uuid);

impl DataSourceId {
    /// Generates a new random identifier.
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }

    /// Parses a UUID string into a [`DataSourceId`].
    pub fn parse(raw: &str) -> Result<Self, uuid::Error> {
        Ok(Self(Uuid::parse_str(raw)?))
    }

    /// Returns the underlying UUID.
    #[must_use]
    pub const fn as_uuid(self) -> Uuid {
        self.0
    }
}

impl Default for DataSourceId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for DataSourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Visual environment classification propagated to tabs, explorer, and grid.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EnvironmentTag {
    Production,
    Staging,
    Development,
    #[default]
    Local,
    /// User-defined label and `#RRGGBB` accent hex color.
    Custom {
        label: String,
        accent_hex: String,
    },
}

impl EnvironmentTag {
    /// Short badge label displayed in the UI.
    #[must_use]
    pub fn label(&self) -> &str {
        match self {
            Self::Production => "PROD",
            Self::Staging => "STAGING",
            Self::Development => "DEV",
            Self::Local => "LOCAL",
            Self::Custom { label, .. } => label.as_str(),
        }
    }

    /// Accessible foreground color hex for **Light** theme (checked >= 4.5:1 vs badge bg).
    #[must_use]
    pub fn light_fg_hex(&self) -> &str {
        match self {
            Self::Production => "#991B1B",
            Self::Staging => "#92400E",
            Self::Development => "#065F46",
            Self::Local => "#1E40AF",
            Self::Custom { accent_hex, .. } => accent_hex.as_str(),
        }
    }

    /// Soft badge background color hex for **Light** theme.
    #[must_use]
    pub fn light_bg_hex(&self) -> &str {
        match self {
            Self::Production => "#FEE2E2",
            Self::Staging => "#FEF3C7",
            Self::Development => "#D1FAE5",
            Self::Local => "#DBEAFE",
            Self::Custom { .. } => "#F1F5F9",
        }
    }

    /// Accessible foreground color hex for **Dark** theme (checked >= 4.5:1 vs badge bg).
    #[must_use]
    pub fn dark_fg_hex(&self) -> &str {
        match self {
            Self::Production => "#FECACA",
            Self::Staging => "#FDE68A",
            Self::Development => "#A7F3D0",
            Self::Local => "#BFDBFE",
            Self::Custom { accent_hex, .. } => accent_hex.as_str(),
        }
    }

    /// Soft badge background color hex for **Dark** theme.
    #[must_use]
    pub fn dark_bg_hex(&self) -> &str {
        match self {
            Self::Production => "#450A0A",
            Self::Staging => "#451A03",
            Self::Development => "#064E3B",
            Self::Local => "#1E3A8A",
            Self::Custom { .. } => "#1E293B",
        }
    }

    /// Whether destructive operations should require heightened confirmation.
    #[must_use]
    pub const fn is_production(&self) -> bool {
        matches!(self, Self::Production)
    }
}

/// TLS/SSL verification mode for database connections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TlsMode {
    Disable,
    #[default]
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

/// SSH authentication method (no plaintext secrets stored here).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SshAuthKind {
    Agent,
    Password,
    PrivateKey { key_path: String },
}

/// Non-secret SSH bastion / tunnel configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshConfig {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth: SshAuthKind,
    /// Optional ProxyJump host specification.
    pub proxy_jump: Option<String>,
    /// Opaque OS Keychain key ID for password or key passphrase.
    pub secret_key_id: Option<String>,
    /// Keepalive interval in seconds (`0` disables keepalive).
    pub keepalive_secs: u64,
}

/// Catalog introspection depth matching DataGrip's 3-level strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntrospectionLevel {
    #[default]
    Auto,
    /// Names only (schemas, tables, views, routines).
    Level1,
    /// Columns, data types, keys, indexes, constraints.
    Level2,
    /// Full including routine/view/trigger source bodies.
    Level3,
}

/// Default query auto-stop threshold (seconds) for local/dev/staging data sources.
pub const DEFAULT_QUERY_TIMEOUT_SECS: u64 = 60;

/// Default stricter query auto-stop threshold (seconds) for Production data sources.
pub const DEFAULT_PROD_QUERY_TIMEOUT_SECS: u64 = 45;

/// Persisted, Git-safe configuration for a single data source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataSourceConfig {
    pub id: DataSourceId,
    pub name: String,
    pub dialect: DialectId,
    /// Explorer group/folder path (e.g. `Work/Payments`).
    pub folder: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub database: Option<String>,
    /// File path for embedded engines (SQLite / DuckDB).
    pub file_path: Option<String>,
    pub username: Option<String>,
    /// Opaque reference into OS Keychain (`keyring`). Never a plaintext password!
    pub secret_key_id: Option<String>,
    pub tls_mode: TlsMode,
    pub tls_ca_cert_path: Option<String>,
    pub ssh: Option<SshConfig>,
    pub env_tag: EnvironmentTag,
    /// Blocks mutating statements client-side and sets read-only session when supported.
    pub read_only: bool,
    /// Default transaction mode (`true` = Auto-commit, `false` = Manual).
    pub auto_commit: bool,
    /// Idle auto-disconnect timeout in seconds (`0` disables reaper).
    pub idle_timeout_secs: u64,
    /// Auto-stop threshold in seconds for running queries:
    /// - `None` uses environment default (`45s` on Production, `60s` otherwise)
    /// - `Some(0)` disables automatic timeout (manual Stop still works)
    /// - `Some(n)` stops queries running longer than `n` seconds.
    #[serde(default)]
    pub query_timeout_secs: Option<u64>,
    /// When `true`, query literals are scrubbed before writing to query history.
    pub disable_literal_history: bool,
    pub introspection_level: IntrospectionLevel,
    pub startup_script: Option<String>,
}

impl DataSourceConfig {
    /// Creates a new configuration with safe production-friendly defaults.
    #[must_use]
    pub fn new(name: impl Into<String>, dialect: DialectId) -> Self {
        let is_embedded = matches!(dialect, DialectId::Sqlite | DialectId::DuckDb);
        Self {
            id: DataSourceId::new(),
            name: name.into(),
            dialect,
            folder: None,
            host: if is_embedded {
                None
            } else {
                Some("127.0.0.1".to_string())
            },
            port: dialect.default_port(),
            database: None,
            file_path: None,
            username: None,
            secret_key_id: None,
            tls_mode: if is_embedded {
                TlsMode::Disable
            } else {
                TlsMode::Prefer
            },
            tls_ca_cert_path: None,
            ssh: None,
            env_tag: EnvironmentTag::Local,
            read_only: false,
            auto_commit: true,
            idle_timeout_secs: 900,
            query_timeout_secs: None,
            disable_literal_history: false,
            introspection_level: IntrospectionLevel::Auto,
            startup_script: None,
        }
    }

    /// Returns the effective query auto-stop threshold in seconds (`0` = disabled).
    #[must_use]
    pub const fn effective_query_timeout_secs(&self) -> u64 {
        match self.query_timeout_secs {
            Some(secs) => secs,
            None if self.env_tag.is_production() => DEFAULT_PROD_QUERY_TIMEOUT_SECS,
            None => DEFAULT_QUERY_TIMEOUT_SECS,
        }
    }

    /// Creates a config tagged as Production with extra safety defaults enabled.
    #[must_use]
    pub fn production(name: impl Into<String>, dialect: DialectId) -> Self {
        let mut cfg = Self::new(name, dialect);
        cfg.env_tag = EnvironmentTag::Production;
        cfg.tls_mode = TlsMode::Require;
        cfg.read_only = true;
        cfg.disable_literal_history = true;
        cfg
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contrast::meets_wcag_aa;

    #[test]
    fn env_tag_badges_meet_wcag_aa() {
        let tags = [
            EnvironmentTag::Production,
            EnvironmentTag::Staging,
            EnvironmentTag::Development,
            EnvironmentTag::Local,
        ];
        for tag in tags {
            assert!(
                meets_wcag_aa(tag.light_fg_hex(), tag.light_bg_hex()),
                "Light badge contrast failed for {:?}",
                tag
            );
            assert!(
                meets_wcag_aa(tag.dark_fg_hex(), tag.dark_bg_hex()),
                "Dark badge contrast failed for {:?}",
                tag
            );
        }
    }

    #[test]
    fn production_defaults_are_safe() {
        let cfg = DataSourceConfig::production("prod-pg", DialectId::PostgreSql);
        assert!(cfg.env_tag.is_production());
        assert!(cfg.read_only);
        assert!(cfg.disable_literal_history);
        assert_eq!(cfg.tls_mode, TlsMode::Require);
        assert!(cfg.secret_key_id.is_none());
        assert_eq!(
            cfg.effective_query_timeout_secs(),
            DEFAULT_PROD_QUERY_TIMEOUT_SECS
        );

        let mut local = DataSourceConfig::new("local-pg", DialectId::PostgreSql);
        assert_eq!(
            local.effective_query_timeout_secs(),
            DEFAULT_QUERY_TIMEOUT_SECS
        );
        local.query_timeout_secs = Some(0);
        assert_eq!(local.effective_query_timeout_secs(), 0);
        local.query_timeout_secs = Some(90);
        assert_eq!(local.effective_query_timeout_secs(), 90);
    }
}
