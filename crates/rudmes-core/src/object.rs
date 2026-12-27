//! Database object paths and dialect-aware safe identifier quoting.

use crate::DialectId;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Kind of catalog object displayed in the Database Explorer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectKind {
    Catalog,
    Schema,
    Table,
    View,
    MaterializedView,
    Column,
    PrimaryKey,
    ForeignKey,
    Index,
    Constraint,
    Function,
    Procedure,
    Trigger,
    Sequence,
    Type,
    Collection,
    KeyNamespace,
}

impl ObjectKind {
    /// Short display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Catalog => "database",
            Self::Schema => "schema",
            Self::Table => "table",
            Self::View => "view",
            Self::MaterializedView => "materialized view",
            Self::Column => "column",
            Self::PrimaryKey => "primary key",
            Self::ForeignKey => "foreign key",
            Self::Index => "index",
            Self::Constraint => "constraint",
            Self::Function => "function",
            Self::Procedure => "procedure",
            Self::Trigger => "trigger",
            Self::Sequence => "sequence",
            Self::Type => "type",
            Self::Collection => "collection",
            Self::KeyNamespace => "namespace",
        }
    }
}

/// Qualified path to a database object.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ObjectPath {
    pub catalog: Option<String>,
    pub schema: Option<String>,
    pub name: String,
    pub kind: ObjectKind,
}

impl ObjectPath {
    /// Creates a path for a table or object within an optional schema.
    #[must_use]
    pub fn new(
        catalog: Option<impl Into<String>>,
        schema: Option<impl Into<String>>,
        name: impl Into<String>,
        kind: ObjectKind,
    ) -> Self {
        Self {
            catalog: catalog.map(Into::into),
            schema: schema.map(Into::into),
            name: name.into(),
            kind,
        }
    }

    /// Creates a simple table path with optional schema.
    #[must_use]
    pub fn table(schema: Option<impl Into<String>>, name: impl Into<String>) -> Self {
        Self::new(None::<String>, schema, name, ObjectKind::Table)
    }

    /// Unquoted human-friendly display name (`catalog.schema.name`).
    #[must_use]
    pub fn qualified_display(&self) -> String {
        let mut parts = Vec::with_capacity(3);
        if let Some(c) = &self.catalog
            && !c.is_empty()
        {
            parts.push(c.as_str());
        }
        if let Some(s) = &self.schema
            && !s.is_empty()
        {
            parts.push(s.as_str());
        }
        parts.push(self.name.as_str());
        parts.join(".")
    }

    /// Safely quotes the full identifier path for the given SQL dialect.
    #[must_use]
    pub fn quote_sql(&self, dialect: DialectId) -> String {
        let mut parts = Vec::with_capacity(3);
        if let Some(c) = &self.catalog
            && !c.is_empty()
        {
            parts.push(quote_ident(dialect, c));
        }
        if let Some(s) = &self.schema
            && !s.is_empty()
        {
            parts.push(quote_ident(dialect, s));
        }
        parts.push(quote_ident(dialect, &self.name));
        parts.join(".")
    }
}

impl fmt::Display for ObjectPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.qualified_display())
    }
}

/// Strictly quotes a SQL identifier according to the dialect's escaping rules.
///
/// Embedded closing delimiters are doubled (`"` → `""`, `` ` `` → `` `` ``,
/// `]` → `]]`), and NUL bytes are stripped to avoid C-string truncation bugs.
#[must_use]
pub fn quote_ident(dialect: DialectId, ident: &str) -> String {
    let (open, close) = dialect.identifier_quote();
    let mut out = String::with_capacity(ident.len() + 2);
    out.push(open);
    for ch in ident.chars() {
        if ch == '\0' {
            continue;
        }
        if ch == close {
            out.push(close);
        }
        out.push(ch);
    }
    out.push(close);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_ident_escapes_delimiters_and_nul() {
        assert_eq!(
            quote_ident(DialectId::PostgreSql, r#"users"; DROP TABLE x; --"#),
            r#""users""; DROP TABLE x; --""#
        );
        assert_eq!(quote_ident(DialectId::MySql, "col`name"), "`col``name`");
        assert_eq!(quote_ident(DialectId::MsSql, "my]table"), "[my]]table]");
        assert_eq!(quote_ident(DialectId::Sqlite, "a\0b"), r#""ab""#);
    }

    #[test]
    fn object_path_qualified_and_quoted() {
        let path = ObjectPath::new(
            Some("app"),
            Some("public"),
            "order items",
            ObjectKind::Table,
        );
        assert_eq!(path.qualified_display(), "app.public.order items");
        assert_eq!(
            path.quote_sql(DialectId::PostgreSql),
            r#""app"."public"."order items""#
        );
        assert_eq!(
            path.quote_sql(DialectId::MySql),
            "`app`.`public`.`order items`"
        );
    }
}
