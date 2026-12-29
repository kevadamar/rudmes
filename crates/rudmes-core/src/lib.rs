//! Pure, UI-free domain primitives for `rudmes`.
//!
//! This crate intentionally has zero GPUI or network dependencies so all core
//! types, quoting rules, error taxonomy, secret redaction, and WCAG contrast
//! checks can be compiled and tested headlessly in milliseconds.

#![forbid(unsafe_code)]

pub mod contrast;
pub mod datasource;
pub mod dialect;
pub mod error;
pub mod object;
pub mod redact;
pub mod secret;
pub mod value;

pub use datasource::{
    DEFAULT_PROD_QUERY_TIMEOUT_SECS, DEFAULT_QUERY_TIMEOUT_SECS, DataSourceConfig, DataSourceId,
    EnvironmentTag, IntrospectionLevel, SshAuthKind, SshConfig, TlsMode,
};
pub use dialect::DialectId;
pub use error::{AppError, ErrorCode, ErrorLocation, Result};
pub use object::{ObjectKind, ObjectPath, quote_ident};
pub use redact::redact_secrets;
pub use secret::SecretString;
pub use value::{ColumnMeta, SqlValue, TruncatedKind};
