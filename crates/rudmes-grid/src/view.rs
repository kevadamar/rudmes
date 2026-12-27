//! Local filtering, multi-column sorting, column management, and view modes (`P3-05`, `P3-06`, `P3-07`).

use crate::store::ChunkedColumnStore;
use std::cmp::Ordering;
use std::collections::HashSet;

/// Client-side sort direction for one column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortDir {
    Asc,
    Desc,
}

/// One column sort entry inside a multi-column sort stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SortSpec {
    pub col: usize,
    pub dir: SortDir,
}

/// Client-side local filter applied without a server round-trip.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalFilter {
    /// If `Some(col)`, match only that column (`ColumnLocalFilter`); else search all (`FindInGrid`).
    pub col: Option<usize>,
    /// Case-insensitive substring query.
    pub query: String,
    /// Optional exact match (`ColumnLocalFilterWithCell`).
    pub exact_value: Option<String>,
}

/// Grid presentation mode (`P3-07`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GridViewMode {
    #[default]
    Table,
    Transpose,
    SingleRecord,
}

/// Column ordering, pinning, hiding, widths, and clipboard copy helpers (`P3-06`).
#[derive(Debug, Clone)]
pub struct ColumnLayout {
    order: Vec<usize>,
    hidden: HashSet<usize>,
    pinned_count: usize,
    widths: Vec<f32>,
}

impl ColumnLayout {
    #[must_use]
    pub fn from_col_count(col_count: usize) -> Self {
        Self {
            order: (0..col_count).collect(),
            hidden: HashSet::new(),
            pinned_count: 0,
            widths: vec![150.0; col_count],
        }
    }

    #[must_use]
    pub fn visible_columns(&self) -> Vec<usize> {
        self.order
            .iter()
            .copied()
            .filter(|c| !self.hidden.contains(c))
            .collect()
    }

    #[must_use]
    pub const fn pinned_count(&self) -> usize {
        self.pinned_count
    }

    #[must_use]
    pub fn width_of(&self, col: usize) -> f32 {
        self.widths.get(col).copied().unwrap_or(150.0)
    }

    pub fn set_width(&mut self, col: usize, width: f32) {
        if let Some(w) = self.widths.get_mut(col) {
            *w = width.clamp(56.0, 900.0);
        }
    }

    /// Computes auto-fit width from column header and sampled visible rows.
    pub fn auto_fit_column(&mut self, col: usize, store: &ChunkedColumnStore) {
        let header_len = store.columns().get(col).map_or(4, |c| c.name.len());
        let mut max_chars = header_len;
        for r in 0..store.row_count().min(100) {
            max_chars = max_chars.max(store.cell_display(r, col).chars().count().min(48));
        }
        self.set_width(col, (max_chars as f32 * 7.6 + 28.0).clamp(72.0, 420.0));
    }

    /// Pins column `col` to the left edge.
    pub fn pin_column(&mut self, col: usize) {
        if let Some(pos) = self.order.iter().position(|&c| c == col) {
            self.order.remove(pos);
            let insert_at = self.pinned_count.min(self.order.len());
            self.order.insert(insert_at, col);
            self.hidden.remove(&col);
            self.pinned_count = (self.pinned_count + 1).min(self.order.len());
        }
    }

    /// Pins every visible column up to and including `col` (`PinUpToHere`).
    pub fn pin_up_to(&mut self, col: usize) {
        let vis = self.visible_columns();
        if let Some(pos) = vis.iter().position(|&c| c == col) {
            self.pinned_count = pos + 1;
        }
    }

    pub fn unpin_all(&mut self) {
        self.pinned_count = 0;
    }

    pub fn hide_column(&mut self, col: usize) {
        self.hidden.insert(col);
    }

    pub fn hide_other_columns(&mut self, keep_col: usize) {
        self.hidden = self
            .order
            .iter()
            .copied()
            .filter(|&c| c != keep_col)
            .collect();
    }

    pub fn show_all(&mut self) {
        self.hidden.clear();
    }

    /// Reorders column `from_col` before `to_col`.
    pub fn move_column(&mut self, from_col: usize, to_col: usize) {
        if from_col == to_col {
            return;
        }
        if let (Some(from_ix), Some(to_ix)) = (
            self.order.iter().position(|&c| c == from_col),
            self.order.iter().position(|&c| c == to_col),
        ) {
            let item = self.order.remove(from_ix);
            self.order.insert(to_ix, item);
        }
    }

    #[must_use]
    pub fn copy_column_names(store: &ChunkedColumnStore, cols: &[usize]) -> String {
        cols.iter()
            .filter_map(|&c| store.columns().get(c).map(|m| m.name.as_str()))
            .collect::<Vec<_>>()
            .join(", ")
    }

    #[must_use]
    pub fn copy_names_and_types(store: &ChunkedColumnStore, cols: &[usize]) -> String {
        cols.iter()
            .filter_map(|&c| {
                store
                    .columns()
                    .get(c)
                    .map(|m| format!("{} {}", m.name, m.data_type))
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Computes the filtered & multi-column-sorted row index map without copying `store`.
#[must_use]
pub fn project_rows(
    store: &ChunkedColumnStore,
    filter: &LocalFilter,
    sorts: &[SortSpec],
) -> Vec<usize> {
    let q_lower = filter.query.trim().to_lowercase();
    let has_query = !q_lower.is_empty();
    let col_count = store.col_count();

    let mut indices: Vec<usize> = (0..store.row_count())
        .filter(|&row| {
            if let Some(ref exact) = filter.exact_value {
                return filter
                    .col
                    .is_some_and(|c| store.cell_display(row, c) == *exact);
            }
            if !has_query {
                return true;
            }
            match filter.col {
                Some(c) => store.cell_display(row, c).to_lowercase().contains(&q_lower),
                None => (0..col_count)
                    .any(|c| store.cell_display(row, c).to_lowercase().contains(&q_lower)),
            }
        })
        .collect();

    if !sorts.is_empty() {
        indices.sort_by(|&a, &b| {
            for spec in sorts {
                let ord = compare_cells(store, a, b, spec.col);
                if ord != Ordering::Equal {
                    return match spec.dir {
                        SortDir::Asc => ord,
                        SortDir::Desc => ord.reverse(),
                    };
                }
            }
            Ordering::Equal
        });
    }
    indices
}

fn compare_cells(store: &ChunkedColumnStore, a: usize, b: usize, col: usize) -> Ordering {
    let a_null = store.is_null(a, col);
    let b_null = store.is_null(b, col);
    match (a_null, b_null) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        (false, false) => {}
    }
    if let (Some(fa), Some(fb)) = (store.cell_as_f64(a, col), store.cell_as_f64(b, col)) {
        return fa.partial_cmp(&fb).unwrap_or(Ordering::Equal);
    }
    store.cell_display(a, col).cmp(&store.cell_display(b, col))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rudmes_core::{ColumnMeta, SqlValue};

    #[test]
    fn filters_and_multi_column_sorts_without_mutating_store() {
        let cols = vec![
            ColumnMeta::new("grp", "text", false, false, 0),
            ColumnMeta::new("score", "int", false, false, 1),
        ];
        let mut store = ChunkedColumnStore::new(cols);
        let _ = store.push_rows(&[
            vec![SqlValue::Text("b".into()), SqlValue::I64(10)],
            vec![SqlValue::Text("a".into()), SqlValue::I64(20)],
            vec![SqlValue::Text("a".into()), SqlValue::I64(5)],
            vec![SqlValue::Text("c".into()), SqlValue::I64(99)],
        ]);

        let filter = LocalFilter {
            col: Some(0),
            query: "a".into(),
            exact_value: None,
        };
        let sorts = vec![SortSpec {
            col: 1,
            dir: SortDir::Asc,
        }];
        assert_eq!(project_rows(&store, &filter, &sorts), vec![2, 1]);

        let mut layout = ColumnLayout::from_col_count(2);
        layout.pin_column(1);
        assert_eq!(layout.visible_columns(), vec![1, 0]);
        assert_eq!(layout.pinned_count(), 1);
    }
}
