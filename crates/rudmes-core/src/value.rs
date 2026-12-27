//! Typed SQL value representation and column metadata.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Kind of large cell whose payload was truncated for lazy loading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TruncatedKind {
    Text,
    Binary,
    Json,
}

/// Column metadata returned by drivers and stored in the catalog cache.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnMeta {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub primary_key: bool,
    pub ordinal: u32,
    pub comment: Option<String>,
    pub is_generated: bool,
}

impl ColumnMeta {
    /// Convenience constructor for standard columns.
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        data_type: impl Into<String>,
        nullable: bool,
        primary_key: bool,
        ordinal: u32,
    ) -> Self {
        Self {
            name: name.into(),
            data_type: data_type.into(),
            nullable,
            primary_key,
            ordinal,
            comment: None,
            is_generated: false,
        }
    }
}

/// Portable, typed value used across drivers, extractors, and single-cell editors.
///
/// Note: large result sets in Phase 3 use `ChunkedColumnStore` in `rudmes-grid`
/// instead of `Vec<Vec<SqlValue>>` to minimize memory overhead.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum SqlValue {
    Null,
    Bool(bool),
    I64(i64),
    F64(f64),
    Decimal(String),
    Text(String),
    Bytes(Vec<u8>),
    Json(String),
    Uuid(String),
    Date(String),
    Time(String),
    Timestamp(String),
    Array(Vec<SqlValue>),
    TruncatedPreview {
        kind: TruncatedKind,
        preview: String,
        total_bytes: u64,
    },
}

impl SqlValue {
    /// Whether this value represents SQL `NULL`.
    #[must_use]
    pub const fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// Formats a compact human-readable preview suitable for grid cells.
    #[must_use]
    pub fn to_display_string(&self) -> String {
        match self {
            Self::Null => "NULL".to_string(),
            Self::Bool(b) => if *b { "true" } else { "false" }.to_string(),
            Self::I64(n) => n.to_string(),
            Self::F64(x) => x.to_string(),
            Self::Decimal(d)
            | Self::Text(d)
            | Self::Json(d)
            | Self::Uuid(d)
            | Self::Date(d)
            | Self::Time(d)
            | Self::Timestamp(d) => d.clone(),
            Self::Bytes(b) => format!("<{} bytes>", b.len()),
            Self::Array(items) => {
                let joined: Vec<String> = items.iter().map(Self::to_display_string).collect();
                format!("[{}]", joined.join(", "))
            }
            Self::TruncatedPreview {
                preview,
                total_bytes,
                ..
            } => format!("{preview}… ({total_bytes} B)"),
        }
    }
}

impl fmt::Display for SqlValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_display_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_formatting() {
        assert!(SqlValue::Null.is_null());
        assert_eq!(SqlValue::Null.to_display_string(), "NULL");
        assert_eq!(SqlValue::I64(42).to_display_string(), "42");
        assert_eq!(
            SqlValue::Bytes(vec![1, 2, 3]).to_display_string(),
            "<3 bytes>"
        );
        assert_eq!(
            SqlValue::Array(vec![SqlValue::I64(1), SqlValue::Text("a".into())]).to_display_string(),
            "[1, a]"
        );
    }
}
