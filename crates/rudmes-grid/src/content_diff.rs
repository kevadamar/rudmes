//! Table Data Content Diff (`ShowContentDiff`, `P5-13`).
//!
//! Compares two [`ChunkedColumnStore`] datasets keyed by primary key (or row
//! ordinal fallback) and generates `INSERT` / `UPDATE` / `DELETE` sync SQL!

use crate::store::ChunkedColumnStore;
use rudmes_core::{DialectId, quote_ident};
use std::collections::BTreeMap;

/// Row classification in a table data content diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContentDiffKind {
    Equal,
    OnlyLeft,
    OnlyRight,
    Modified { changed_cols: Vec<usize> },
}

/// One row pair inside a [`diff_table_contents`] result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentDiffRow {
    pub key: String,
    pub left_row: Option<usize>,
    pub right_row: Option<usize>,
    pub kind: ContentDiffKind,
}

/// Compares `left` and `right` datasets by primary key column indices (`pk_cols`).
#[must_use]
pub fn diff_table_contents(
    left: &ChunkedColumnStore,
    right: &ChunkedColumnStore,
    pk_cols: &[usize],
) -> Vec<ContentDiffRow> {
    let key_for = |store: &ChunkedColumnStore, r: usize| -> String {
        if pk_cols.is_empty() {
            r.to_string()
        } else {
            pk_cols
                .iter()
                .map(|&c| store.cell_display(r, c))
                .collect::<Vec<_>>()
                .join("|")
        }
    };

    let mut l_map: BTreeMap<String, usize> = BTreeMap::new();
    for r in 0..left.row_count() {
        l_map.insert(key_for(left, r), r);
    }
    let mut r_map: BTreeMap<String, usize> = BTreeMap::new();
    for r in 0..right.row_count() {
        r_map.insert(key_for(right, r), r);
    }

    let mut keys: Vec<String> = l_map.keys().chain(r_map.keys()).cloned().collect();
    keys.sort();
    keys.dedup();

    let col_count = left.col_count().min(right.col_count());
    let mut out = Vec::with_capacity(keys.len());
    for key in keys {
        match (l_map.get(&key).copied(), r_map.get(&key).copied()) {
            (Some(lr), None) => out.push(ContentDiffRow {
                key,
                left_row: Some(lr),
                right_row: None,
                kind: ContentDiffKind::OnlyLeft,
            }),
            (None, Some(rr)) => out.push(ContentDiffRow {
                key,
                left_row: None,
                right_row: Some(rr),
                kind: ContentDiffKind::OnlyRight,
            }),
            (Some(lr), Some(rr)) => {
                let changed: Vec<usize> = (0..col_count)
                    .filter(|&c| left.cell_display(lr, c) != right.cell_display(rr, c))
                    .collect();
                let kind = if changed.is_empty() {
                    ContentDiffKind::Equal
                } else {
                    ContentDiffKind::Modified {
                        changed_cols: changed,
                    }
                };
                out.push(ContentDiffRow {
                    key,
                    left_row: Some(lr),
                    right_row: Some(rr),
                    kind,
                });
            }
            (None, None) => {}
        }
    }
    out
}

/// Generates sync DML (`INSERT`/`UPDATE`/`DELETE`) to align `right` with `left`.
#[must_use]
pub fn generate_content_sync_sql(
    dialect: DialectId,
    table: &str,
    left: &ChunkedColumnStore,
    right: &ChunkedColumnStore,
    pk_cols: &[usize],
    diffs: &[ContentDiffRow],
) -> Vec<String> {
    let fq = quote_ident(dialect, table);
    let cols = left.columns();
    let mut sqls = Vec::new();
    for d in diffs {
        match &d.kind {
            ContentDiffKind::OnlyLeft => {
                if let Some(lr) = d.left_row {
                    let names: Vec<String> =
                        cols.iter().map(|c| quote_ident(dialect, &c.name)).collect();
                    let vals: Vec<String> = (0..cols.len()).map(|c| lit(left, lr, c)).collect();
                    sqls.push(format!(
                        "INSERT INTO {fq} ({}) VALUES ({});",
                        names.join(", "),
                        vals.join(", ")
                    ));
                }
            }
            ContentDiffKind::OnlyRight => {
                if let Some(rr) = d.right_row {
                    let pred = pk_pred(dialect, right, rr, pk_cols);
                    sqls.push(format!("DELETE FROM {fq} WHERE {pred};"));
                }
            }
            ContentDiffKind::Modified { changed_cols } => {
                if let Some(lr) = d.left_row {
                    let sets: Vec<String> = changed_cols
                        .iter()
                        .filter_map(|&c| {
                            cols.get(c).map(|m| {
                                format!("{} = {}", quote_ident(dialect, &m.name), lit(left, lr, c))
                            })
                        })
                        .collect();
                    let pred = pk_pred(dialect, left, lr, pk_cols);
                    sqls.push(format!("UPDATE {fq} SET {} WHERE {pred};", sets.join(", ")));
                }
            }
            ContentDiffKind::Equal => {}
        }
    }
    sqls
}

fn lit(store: &ChunkedColumnStore, r: usize, c: usize) -> String {
    if store.is_null(r, c) {
        "NULL".to_string()
    } else if let Some(n) = store.cell_as_f64(r, c) {
        if n.fract() == 0.0 && n.abs() < 1e15 {
            format!("{n:.0}")
        } else {
            n.to_string()
        }
    } else {
        format!("'{}'", store.cell_display(r, c).replace('\'', "''"))
    }
}

fn pk_pred(dialect: DialectId, store: &ChunkedColumnStore, r: usize, pk_cols: &[usize]) -> String {
    pk_cols
        .iter()
        .filter_map(|&c| {
            store
                .columns()
                .get(c)
                .map(|m| format!("{} = {}", quote_ident(dialect, &m.name), lit(store, r, c)))
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rudmes_core::{ColumnMeta, SqlValue};

    #[test]
    fn diffs_rows_by_pk_and_emits_sync_sql() {
        let cols = vec![
            ColumnMeta::new("id", "int", false, true, 0),
            ColumnMeta::new("name", "text", false, false, 1),
        ];
        let mut left = ChunkedColumnStore::new(cols.clone());
        let _ = left.push_rows(&[
            vec![SqlValue::I64(1), SqlValue::Text("Alice2".into())],
            vec![SqlValue::I64(2), SqlValue::Text("Bob".into())],
        ]);
        let mut right = ChunkedColumnStore::new(cols);
        let _ = right.push_rows(&[
            vec![SqlValue::I64(1), SqlValue::Text("Alice".into())],
            vec![SqlValue::I64(3), SqlValue::Text("Carol".into())],
        ]);
        let diffs = diff_table_contents(&left, &right, &[0]);
        let sqls =
            generate_content_sync_sql(DialectId::PostgreSql, "users", &left, &right, &[0], &diffs);
        assert!(
            sqls.iter()
                .any(|s| s.starts_with("UPDATE \"users\" SET \"name\" = 'Alice2'"))
        );
        assert!(sqls.iter().any(|s| s.starts_with("INSERT INTO \"users\"")));
        assert!(sqls.iter().any(|s| s.starts_with("DELETE FROM \"users\"")));
    }
}
