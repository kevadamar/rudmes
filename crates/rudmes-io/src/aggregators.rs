//! 10 Built-in Selection Aggregators (`P5-03`) integrated with `rudmes-grid`.

use rudmes_grid::{ChunkedColumnStore, SelectionAggregates, aggregate_selection};

/// Named aggregator functions matching DataGrip's status-bar aggregator picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggregatorKind {
    Avg,
    Sum,
    Min,
    Max,
    Count,
    CountNums,
    Median,
    Rows,
    Cols,
    CoefficientOfVariation,
}

impl AggregatorKind {
    pub const ALL: &'static [Self] = &[
        Self::Avg,
        Self::Sum,
        Self::Min,
        Self::Max,
        Self::Count,
        Self::CountNums,
        Self::Median,
        Self::Rows,
        Self::Cols,
        Self::CoefficientOfVariation,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Avg => "AVG",
            Self::Sum => "SUM",
            Self::Min => "MIN",
            Self::Max => "MAX",
            Self::Count => "COUNT",
            Self::CountNums => "COUNT_NUMS",
            Self::Median => "MEDIAN",
            Self::Rows => "ROWS",
            Self::Cols => "COLS",
            Self::CoefficientOfVariation => "COEFFICIENT_OF_VARIATION",
        }
    }

    /// Formats one aggregator value for clipboard copy or status bar.
    #[must_use]
    pub fn format_value(self, agg: &SelectionAggregates) -> String {
        match self {
            Self::Avg => fmt_opt(agg.avg),
            Self::Sum => fmt_opt(agg.sum),
            Self::Min => fmt_opt(agg.min),
            Self::Max => fmt_opt(agg.max),
            Self::Count => agg.count.to_string(),
            Self::CountNums => agg.count_nums.to_string(),
            Self::Median => fmt_opt(agg.median),
            Self::Rows => agg.rows.to_string(),
            Self::Cols => agg.cols.to_string(),
            Self::CoefficientOfVariation => fmt_opt(agg.cv),
        }
    }
}

/// Computes all 10 built-in aggregators and returns a compact summary line.
#[must_use]
pub fn compute_all_aggregators(
    store: &ChunkedColumnStore,
    rows: &[usize],
    cols: &[usize],
) -> Vec<(AggregatorKind, String)> {
    let agg = aggregate_selection(store, rows, cols);
    AggregatorKind::ALL
        .iter()
        .map(|&kind| (kind, kind.format_value(&agg)))
        .collect()
}

fn fmt_opt(v: Option<f64>) -> String {
    v.map_or_else(|| "n/a".to_string(), |x| format!("{x:.4}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rudmes_core::{ColumnMeta, SqlValue};

    #[test]
    fn computes_all_10_named_aggregators() {
        let cols = vec![ColumnMeta::new("v", "float", false, false, 0)];
        let mut store = ChunkedColumnStore::new(cols);
        let _ = store.push_rows(&[vec![SqlValue::F64(10.0)], vec![SqlValue::F64(20.0)]]);
        let items = compute_all_aggregators(&store, &[0, 1], &[0]);
        assert_eq!(items.len(), 10);
        assert_eq!(items[1].1, "30.0000"); // SUM
    }
}
