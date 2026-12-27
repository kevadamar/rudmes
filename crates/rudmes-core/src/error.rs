//! Structured error types with actionable remediation hints and editor locations.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Convenience result alias using [`AppError`].
pub type Result<T> = std::result::Result<T, AppError>;

/// Machine-readable error category for UI badges and telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    Config,
    Storage,
    Migration,
    Connection,
    Authentication,
    Tls,
    SshHostKey,
    ReadOnlyGuard,
    TransactionBroken,
    QuerySyntax,
    QueryTimeout,
    QueryCancelled,
    Internal,
}

/// Optional 1-indexed line and column inside a SQL editor for jump-to-error UX.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorLocation {
    pub line: u32,
    pub column: u32,
}

/// Structured error returned by library crates in `rudmes`.
#[derive(Debug, Error)]
#[error("{message}")]
pub struct AppError {
    pub code: ErrorCode,
    pub message: String,
    pub remediation: Option<String>,
    pub location: Option<ErrorLocation>,
    #[source]
    pub source: Option<Box<dyn std::error::Error + Send + Sync + 'static>>,
}

impl AppError {
    /// Creates a new error with the given category and human-readable message.
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            remediation: None,
            location: None,
            source: None,
        }
    }

    /// Attaches an actionable suggestion shown to the user.
    #[must_use]
    pub fn with_remediation(mut self, hint: impl Into<String>) -> Self {
        self.remediation = Some(hint.into());
        self
    }

    /// Attaches a 1-indexed line/column location for editor underlining.
    #[must_use]
    pub const fn with_location(mut self, line: u32, column: u32) -> Self {
        self.location = Some(ErrorLocation { line, column });
        self
    }

    /// Attaches an underlying cause error.
    #[must_use]
    pub fn with_source(mut self, source: impl std::error::Error + Send + Sync + 'static) -> Self {
        self.source = Some(Box::new(source));
        self
    }

    /// Helper for storage errors.
    #[must_use]
    pub fn storage(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Storage, message)
    }

    /// Helper for configuration errors.
    #[must_use]
    pub fn config(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Config, message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_preserves_metadata() {
        let err = AppError::new(ErrorCode::QuerySyntax, "syntax error near FROM")
            .with_location(12, 8)
            .with_remediation("Check missing comma on the previous line.");
        assert_eq!(err.code, ErrorCode::QuerySyntax);
        assert_eq!(
            err.location,
            Some(ErrorLocation {
                line: 12,
                column: 8
            })
        );
        assert!(err.remediation.is_some());
    }
}
