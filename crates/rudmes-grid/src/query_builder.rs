//! Server-side pagination and dialect-aware `WHERE` / `ORDER BY` query builder (`P3-03`, `P3-04`, `P3-18`).

use rudmes_core::{DialectId, quote_ident};
use serde::{Deserialize, Serialize};

/// Preset page sizes matching DataGrip's result pagination controls.
pub const PAGE_SIZE_PRESETS: &[usize] = &[500, 1_000, 5_000];

/// Tracks server-side pagination state for a table or view tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageState {
    pub page_index: usize,
    pub page_size: usize,
    pub total_rows: Option<u64>,
}

impl Default for PageState {
    fn default() -> Self {
        Self {
            page_index: 0,
            page_size: 500,
            total_rows: None,
        }
    }
}

impl PageState {
    #[must_use]
    pub fn new(page_size: usize) -> Self {
        Self {
            page_index: 0,
            page_size: page_size.max(1),
            total_rows: None,
        }
    }

    #[must_use]
    pub const fn offset(&self) -> u64 {
        (self.page_index as u64).saturating_mul(self.page_size as u64)
    }

    #[must_use]
    pub fn total_pages(&self) -> Option<usize> {
        self.total_rows
            .map(|total| (total as usize).div_ceil(self.page_size).max(1))
    }

    pub fn first_page(&mut self) {
        self.page_index = 0;
    }

    pub fn prev_page(&mut self) {
        self.page_index = self.page_index.saturating_sub(1);
    }

    pub fn next_page(&mut self) {
        if let Some(pages) = self.total_pages() {
            if self.page_index + 1 < pages {
                self.page_index += 1;
            }
        } else {
            self.page_index += 1;
        }
    }

    pub fn last_page(&mut self) {
        if let Some(pages) = self.total_pages() {
            self.page_index = pages.saturating_sub(1);
        }
    }

    /// Jumps to the page containing 1-indexed `row_number`.
    pub fn goto_row(&mut self, row_number: u64) {
        let zero_based = row_number.saturating_sub(1);
        let target_page = (zero_based / self.page_size as u64) as usize;
        self.page_index = if let Some(pages) = self.total_pages() {
            target_page.min(pages.saturating_sub(1))
        } else {
            target_page
        };
    }

    pub fn set_page_size(&mut self, new_size: usize) {
        self.page_size = new_size.max(1);
        self.page_index = 0;
    }
}

/// Complete specification used to build paginated `SELECT` and `COUNT(*)` SQL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataQuerySpec {
    pub dialect: DialectId,
    pub schema: Option<String>,
    pub table: String,
    pub where_clause: String,
    pub order_by_clause: String,
    pub page: PageState,
}

impl DataQuerySpec {
    #[must_use]
    pub fn for_table(dialect: DialectId, schema: Option<String>, table: String) -> Self {
        Self {
            dialect,
            schema,
            table,
            where_clause: String::new(),
            order_by_clause: String::new(),
            page: PageState::default(),
        }
    }

    /// Formats the quoted target table identifier (`schema.table` or `table`).
    #[must_use]
    pub fn qualified_table(&self) -> String {
        let tbl = quote_ident(self.dialect, &self.table);
        match self.schema.as_deref().map(str::trim) {
            Some(s) if !s.is_empty() && !(self.dialect == DialectId::Sqlite && s == "main") => {
                format!("{}.{tbl}", quote_ident(self.dialect, s))
            }
            _ => tbl,
        }
    }

    /// Builds the paginated `SELECT *` statement for this grid view (`ShowQuery` / `CopyQuery`).
    #[must_use]
    pub fn build_select_sql(&self) -> String {
        let mut sql = format!("SELECT * FROM {}", self.qualified_table());
        let where_trimmed = self.where_clause.trim();
        if !where_trimmed.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(where_trimmed);
        }
        let order_trimmed = self.order_by_clause.trim();
        if !order_trimmed.is_empty() {
            sql.push_str(" ORDER BY ");
            sql.push_str(order_trimmed);
        }
        let limit = self.page.page_size;
        let offset = self.page.offset();
        match self.dialect {
            DialectId::MsSql => {
                if order_trimmed.is_empty() {
                    sql.push_str(" ORDER BY (SELECT NULL)");
                }
                sql.push_str(&format!(
                    " OFFSET {offset} ROWS FETCH NEXT {limit} ROWS ONLY"
                ));
            }
            _ => {
                sql.push_str(&format!(" LIMIT {limit} OFFSET {offset}"));
            }
        }
        sql
    }

    /// Builds the on-demand `SELECT COUNT(*)` statement respecting active `WHERE`.
    #[must_use]
    pub fn build_count_sql(&self) -> String {
        let mut sql = format!(
            "SELECT COUNT(*) AS row_count FROM {}",
            self.qualified_table()
        );
        let where_trimmed = self.where_clause.trim();
        if !where_trimmed.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(where_trimmed);
        }
        sql
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_dialect_aware_paginated_select_and_count() {
        let mut spec = DataQuerySpec::for_table(
            DialectId::PostgreSql,
            Some("public".into()),
            "user\"data".into(),
        );
        spec.where_clause = "active = true".into();
        spec.order_by_clause = "id DESC".into();
        spec.page.page_size = 500;
        spec.page.page_index = 2;

        assert_eq!(
            spec.build_select_sql(),
            "SELECT * FROM \"public\".\"user\"\"data\" WHERE active = true ORDER BY id DESC LIMIT 500 OFFSET 1000"
        );
        assert_eq!(
            spec.build_count_sql(),
            "SELECT COUNT(*) AS row_count FROM \"public\".\"user\"\"data\" WHERE active = true"
        );

        let mut mssql =
            DataQuerySpec::for_table(DialectId::MsSql, Some("dbo".into()), "orders".into());
        mssql.page.goto_row(1200);
        assert_eq!(mssql.page.page_index, 2);
        assert_eq!(
            mssql.build_select_sql(),
            "SELECT * FROM [dbo].[orders] ORDER BY (SELECT NULL) OFFSET 1000 ROWS FETCH NEXT 500 ROWS ONLY"
        );
    }
}
