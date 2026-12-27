//! Staged inline editing, Undo/Redo stack, quick cell actions, TSV paste,
//! and dialect-aware DML Preview generator (`P3-11`, `P3-12`, `P3-13`, `P3-14`, `P3-22`).

use crate::store::ChunkedColumnStore;
use rudmes_core::{ColumnMeta, DialectId, SqlValue, quote_ident};
use std::collections::{BTreeMap, BTreeSet};

/// One staged replacement value for a cell.
#[derive(Debug, Clone, PartialEq)]
pub enum CellPatch {
    Value(SqlValue),
    SqlExpression(String),
    Null,
    DefaultValue,
}

impl CellPatch {
    /// Human-readable preview shown inside the virtual grid while staged.
    #[must_use]
    pub fn display(&self) -> String {
        match self {
            Self::Value(v) => v.to_display_string(),
            Self::SqlExpression(expr) => format!("={expr}"),
            Self::Null => "NULL".to_string(),
            Self::DefaultValue => "<DEFAULT>".to_string(),
        }
    }

    /// Formats the patch as a safe SQL literal/expression for DML preview.
    #[must_use]
    pub fn to_sql_literal(&self) -> String {
        match self {
            Self::Null => "NULL".to_string(),
            Self::DefaultValue => "DEFAULT".to_string(),
            Self::SqlExpression(expr) => expr.clone(),
            Self::Value(v) => format_sql_value(v),
        }
    }
}

/// Visual status for a row inside the grid (`hijau=insert, biru=update, merah=delete`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowStatus {
    Clean,
    Updated,
    Inserted,
    Deleted,
}

/// Reversible mutation command stored in Undo/Redo stacks (`P3-22`).
#[derive(Debug, Clone)]
enum MutationSnapshot {
    Updates(BTreeMap<usize, BTreeMap<usize, CellPatch>>),
    Inserts(Vec<Vec<CellPatch>>),
    Deletes(BTreeSet<usize>),
}

#[derive(Debug, Clone)]
struct FullState {
    updates: MutationSnapshot,
    inserts: MutationSnapshot,
    deletes: MutationSnapshot,
}

/// Tracks staged cell updates, new/cloned rows, and deleted rows with full Undo/Redo.
#[derive(Debug, Clone, Default)]
pub struct StagedMutationTracker {
    updates: BTreeMap<usize, BTreeMap<usize, CellPatch>>,
    inserts: Vec<Vec<CellPatch>>,
    deletes: BTreeSet<usize>,
    skip_generated: bool,
    undo_stack: Vec<FullState>,
    redo_stack: Vec<FullState>,
}

impl StagedMutationTracker {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_skip_generated(&mut self, skip: bool) {
        self.skip_generated = skip;
    }

    #[must_use]
    pub const fn skip_generated(&self) -> bool {
        self.skip_generated
    }

    #[must_use]
    pub fn is_dirty(&self) -> bool {
        !self.updates.is_empty() || !self.inserts.is_empty() || !self.deletes.is_empty()
    }

    #[must_use]
    pub fn dirty_count(&self) -> usize {
        self.updates.len() + self.inserts.len() + self.deletes.len()
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    #[must_use]
    pub fn inserted_rows(&self) -> &[Vec<CellPatch>] {
        &self.inserts
    }

    #[must_use]
    pub fn row_status(&self, row: usize) -> RowStatus {
        if self.deletes.contains(&row) {
            RowStatus::Deleted
        } else if self.updates.contains_key(&row) {
            RowStatus::Updated
        } else {
            RowStatus::Clean
        }
    }

    #[must_use]
    pub fn staged_cell(&self, row: usize, col: usize) -> Option<&CellPatch> {
        self.updates.get(&row)?.get(&col)
    }

    /// Stages a cell edit (skips generated/computed columns when `skip_generated` is true).
    pub fn set_cell(
        &mut self,
        row: usize,
        col: usize,
        meta: Option<&ColumnMeta>,
        patch: CellPatch,
    ) {
        if self.skip_generated && meta.is_some_and(|m| m.is_generated) {
            return;
        }
        self.push_undo();
        self.updates.entry(row).or_default().insert(col, patch);
    }

    /// Quick actions (`P3-12`).
    pub fn set_null(&mut self, row: usize, col: usize, meta: Option<&ColumnMeta>) {
        self.set_cell(row, col, meta, CellPatch::Null);
    }

    pub fn set_default(&mut self, row: usize, col: usize, meta: Option<&ColumnMeta>) {
        self.set_cell(row, col, meta, CellPatch::DefaultValue);
    }

    pub fn insert_random_uuid(&mut self, row: usize, col: usize, meta: Option<&ColumnMeta>) {
        let id = uuid::Uuid::new_v4().to_string();
        self.set_cell(row, col, meta, CellPatch::Value(SqlValue::Uuid(id)));
    }

    pub fn set_now_expression(&mut self, row: usize, col: usize, meta: Option<&ColumnMeta>) {
        self.set_cell(
            row,
            col,
            meta,
            CellPatch::SqlExpression("CURRENT_TIMESTAMP".to_string()),
        );
    }

    /// Stages a brand-new blank row (`AddRow`).
    pub fn add_row(&mut self, col_count: usize) -> usize {
        self.push_undo();
        self.inserts.push(vec![CellPatch::DefaultValue; col_count]);
        self.inserts.len().saturating_sub(1)
    }

    /// Clones an existing row into staged inserts (`CloneRow`).
    pub fn clone_row(&mut self, store: &ChunkedColumnStore, source_row: usize) -> usize {
        self.push_undo();
        let patches: Vec<CellPatch> = (0..store.col_count())
            .map(|c| {
                let meta = store.columns().get(c);
                if self.skip_generated && meta.is_some_and(|m| m.is_generated) {
                    CellPatch::DefaultValue
                } else {
                    match store.cell_value(source_row, c) {
                        SqlValue::Null => CellPatch::Null,
                        v => CellPatch::Value(v),
                    }
                }
            })
            .collect();
        self.inserts.push(patches);
        self.inserts.len().saturating_sub(1)
    }

    /// Marks rows for deletion (`DeleteRows`).
    pub fn delete_rows(&mut self, rows: &[usize]) {
        if rows.is_empty() {
            return;
        }
        self.push_undo();
        for &r in rows {
            self.deletes.insert(r);
        }
    }

    /// Applies multi-cell TSV/CSV clipboard paste starting at `(start_row, start_col)`.
    pub fn apply_tsv_paste(
        &mut self,
        tsv: &str,
        start_row: usize,
        start_col: usize,
        store: &ChunkedColumnStore,
    ) -> usize {
        let matrix = parse_tsv_paste(tsv);
        if matrix.is_empty() {
            return 0;
        }
        self.push_undo();
        let mut applied = 0;
        for (dr, cols) in matrix.into_iter().enumerate() {
            let r = start_row + dr;
            if r >= store.row_count() {
                let mut new_row = vec![CellPatch::Null; store.col_count()];
                for (dc, cell) in cols.into_iter().enumerate() {
                    let c = start_col + dc;
                    if c < new_row.len() {
                        new_row[c] = parse_cell_patch(&cell);
                        applied += 1;
                    }
                }
                self.inserts.push(new_row);
            } else {
                for (dc, cell) in cols.into_iter().enumerate() {
                    let c = start_col + dc;
                    if c < store.col_count() {
                        let skip = self.skip_generated
                            && store.columns().get(c).is_some_and(|m| m.is_generated);
                        if !skip {
                            self.updates
                                .entry(r)
                                .or_default()
                                .insert(c, parse_cell_patch(&cell));
                            applied += 1;
                        }
                    }
                }
            }
        }
        applied
    }

    /// Reverts a single row's staged update/delete (`RevertSelected`).
    pub fn revert_row(&mut self, row: usize) {
        if self.updates.contains_key(&row) || self.deletes.contains(&row) {
            self.push_undo();
            self.updates.remove(&row);
            self.deletes.remove(&row);
        }
    }

    /// Clears all staged edits.
    pub fn revert_all(&mut self) {
        if !self.is_dirty() {
            return;
        }
        self.push_undo();
        self.updates.clear();
        self.inserts.clear();
        self.deletes.clear();
    }

    /// Clears all staged edits AND history after successful `Submit`.
    pub fn clear_committed(&mut self) {
        self.updates.clear();
        self.inserts.clear();
        self.deletes.clear();
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    /// Steps backward in the staged edit history.
    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        let current = self.snapshot();
        self.redo_stack.push(current);
        self.restore(prev);
        true
    }

    /// Steps forward in the staged edit history.
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        let current = self.snapshot();
        self.undo_stack.push(current);
        self.restore(next);
        true
    }

    /// Generates dialect-aware `INSERT` / `UPDATE` / `DELETE` preview statements (`P3-13`).
    #[must_use]
    pub fn preview_dml(
        &self,
        dialect: DialectId,
        schema: Option<&str>,
        table: &str,
        store: &ChunkedColumnStore,
    ) -> Vec<String> {
        let fq = qualified_name(dialect, schema, table);
        let cols = store.columns();
        let pk_cols: Vec<usize> = cols
            .iter()
            .enumerate()
            .filter(|(_, c)| c.primary_key)
            .map(|(i, _)| i)
            .collect();

        let mut statements = Vec::new();

        for (row_ix, patches) in &self.updates {
            if self.deletes.contains(row_ix) || patches.is_empty() {
                continue;
            }
            let set_clauses: Vec<String> = patches
                .iter()
                .filter_map(|(&c, patch)| {
                    cols.get(c).map(|m| {
                        format!(
                            "{} = {}",
                            quote_ident(dialect, &m.name),
                            patch.to_sql_literal()
                        )
                    })
                })
                .collect();
            let where_clause = build_row_predicate(dialect, store, *row_ix, &pk_cols);
            statements.push(format!(
                "UPDATE {fq} SET {} WHERE {where_clause};",
                set_clauses.join(", ")
            ));
        }

        for row_ix in &self.deletes {
            let where_clause = build_row_predicate(dialect, store, *row_ix, &pk_cols);
            statements.push(format!("DELETE FROM {fq} WHERE {where_clause};"));
        }

        for insert in &self.inserts {
            let mut col_names = Vec::new();
            let mut values = Vec::new();
            for (c, patch) in insert.iter().enumerate() {
                let Some(meta) = cols.get(c) else {
                    continue;
                };
                if self.skip_generated && meta.is_generated {
                    continue;
                }
                col_names.push(quote_ident(dialect, &meta.name));
                values.push(patch.to_sql_literal());
            }
            if !col_names.is_empty() {
                statements.push(format!(
                    "INSERT INTO {fq} ({}) VALUES ({});",
                    col_names.join(", "),
                    values.join(", ")
                ));
            }
        }

        statements
    }

    fn snapshot(&self) -> FullState {
        FullState {
            updates: MutationSnapshot::Updates(self.updates.clone()),
            inserts: MutationSnapshot::Inserts(self.inserts.clone()),
            deletes: MutationSnapshot::Deletes(self.deletes.clone()),
        }
    }

    fn restore(&mut self, state: FullState) {
        if let MutationSnapshot::Updates(u) = state.updates {
            self.updates = u;
        }
        if let MutationSnapshot::Inserts(i) = state.inserts {
            self.inserts = i;
        }
        if let MutationSnapshot::Deletes(d) = state.deletes {
            self.deletes = d;
        }
    }

    fn push_undo(&mut self) {
        let snap = self.snapshot();
        if self.undo_stack.len() >= 100 {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(snap);
        self.redo_stack.clear();
    }
}

/// Parses clipboard TSV (or fallback comma-separated single lines) into a cell matrix.
#[must_use]
pub fn parse_tsv_paste(raw: &str) -> Vec<Vec<String>> {
    raw.lines()
        .filter(|l| !l.is_empty())
        .map(|line| line.split('\t').map(str::to_string).collect())
        .collect()
}

fn parse_cell_patch(raw: &str) -> CellPatch {
    if raw.eq_ignore_ascii_case("NULL") {
        CellPatch::Null
    } else {
        CellPatch::Value(SqlValue::Text(raw.to_string()))
    }
}

fn build_row_predicate(
    dialect: DialectId,
    store: &ChunkedColumnStore,
    row_ix: usize,
    pk_cols: &[usize],
) -> String {
    let key_cols: Vec<usize> = if pk_cols.is_empty() {
        (0..store.col_count()).collect()
    } else {
        pk_cols.to_vec()
    };
    let parts: Vec<String> = key_cols
        .into_iter()
        .filter_map(|c| {
            let meta = store.columns().get(c)?;
            let ident = quote_ident(dialect, &meta.name);
            let val = store.cell_value(row_ix, c);
            if matches!(val, SqlValue::Bytes(_)) && pk_cols.is_empty() {
                return None;
            }
            if val.is_null() {
                Some(format!("{ident} IS NULL"))
            } else {
                Some(format!("{ident} = {}", format_sql_value(&val)))
            }
        })
        .collect();
    if parts.is_empty() {
        "1 = 0".to_string()
    } else {
        parts.join(" AND ")
    }
}

fn qualified_name(dialect: DialectId, schema: Option<&str>, table: &str) -> String {
    let t = quote_ident(dialect, table);
    match schema.map(str::trim) {
        Some(s) if !s.is_empty() && !(dialect == DialectId::Sqlite && s == "main") => {
            format!("{}.{t}", quote_ident(dialect, s))
        }
        _ => t,
    }
}

fn format_sql_value(value: &SqlValue) -> String {
    match value {
        SqlValue::Null => "NULL".to_string(),
        SqlValue::Bool(b) => if *b { "TRUE" } else { "FALSE" }.to_string(),
        SqlValue::I64(n) => n.to_string(),
        SqlValue::F64(x) => x.to_string(),
        SqlValue::Decimal(d) => d.clone(),
        SqlValue::Text(s)
        | SqlValue::Json(s)
        | SqlValue::Uuid(s)
        | SqlValue::Date(s)
        | SqlValue::Time(s)
        | SqlValue::Timestamp(s) => format!("'{}'", s.replace('\'', "''")),
        SqlValue::Bytes(bytes) => {
            let mut hex = String::with_capacity(bytes.len() * 2 + 3);
            hex.push_str("X'");
            for b in bytes {
                use std::fmt::Write;
                let _ = write!(&mut hex, "{b:02X}");
            }
            hex.push('\'');
            hex
        }
        SqlValue::Array(items) => {
            let joined: Vec<String> = items.iter().map(format_sql_value).collect();
            format!("ARRAY[{}]", joined.join(", "))
        }
        SqlValue::TruncatedPreview { preview, .. } => format!("'{}'", preview.replace('\'', "''")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_edits_undo_redo_and_generates_pk_dml() {
        let cols = vec![
            ColumnMeta::new("id", "integer", false, true, 0),
            ColumnMeta::new("name", "text", true, false, 1),
        ];
        let mut store = ChunkedColumnStore::new(cols.clone());
        let _ = store.push_rows(&[vec![SqlValue::I64(7), SqlValue::Text("Alice".into())]]);

        let mut tracker = StagedMutationTracker::new();
        tracker.set_cell(
            0,
            1,
            cols.get(1),
            CellPatch::Value(SqlValue::Text("O'Brien".into())),
        );
        assert!(tracker.is_dirty());
        let dml = tracker.preview_dml(DialectId::PostgreSql, Some("public"), "users", &store);
        assert_eq!(
            dml,
            vec!["UPDATE \"public\".\"users\" SET \"name\" = 'O''Brien' WHERE \"id\" = 7;"]
        );

        assert!(tracker.undo());
        assert!(!tracker.is_dirty());
        assert!(tracker.redo());
        assert!(tracker.is_dirty());

        let pasted = tracker.apply_tsv_paste("99\tBob\n100\tCarol", 1, 0, &store);
        assert_eq!(pasted, 4);
        assert_eq!(tracker.inserted_rows().len(), 2);
    }
}
