//! Column statistics, mini distribution histogram, heatmap scaling, and
//! 10 built-in selection aggregators (`P3-08`, `P3-10`).

use crate::store::ChunkedColumnStore;
use std::collections::HashSet;

/// Detailed summary for one column (`ColumnStats` panel).
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnStats {
    pub col: usize,
    pub row_count: usize,
    pub null_count: usize,
    pub distinct_count: usize,
    pub min_num: Option<f64>,
    pub max_num: Option<f64>,
    pub avg: Option<f64>,
    pub median: Option<f64>,
    /// Up to 8 buckets `(upper_bound, count)` for mini distribution bars.
    pub histogram: Vec<(f64, u64)>,
}

/// Heatmap normalization mode (`P3-08`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeatmapMode {
    Off,
    Sequential,
    Diverging,
}

/// Computes statistics for column `col` across visible rows.
#[must_use]
pub fn compute_column_stats(store: &ChunkedColumnStore, rows: &[usize], col: usize) -> ColumnStats {
    let mut null_count = 0usize;
    let mut distinct = HashSet::new();
    let mut nums = Vec::new();

    for &r in rows {
        if store.is_null(r, col) {
            null_count += 1;
        } else {
            distinct.insert(store.cell_display(r, col));
            if let Some(n) = store.cell_as_f64(r, col) {
                nums.push(n);
            }
        }
    }

    nums.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let (min_num, max_num, avg, median, histogram) = if nums.is_empty() {
        (None, None, None, None, Vec::new())
    } else {
        let min_v = nums[0];
        let max_v = nums[nums.len() - 1];
        let sum: f64 = nums.iter().sum();
        let avg_v = sum / nums.len() as f64;
        let med_v = compute_median(&nums);
        let hist = build_histogram(&nums, min_v, max_v, 8);
        (Some(min_v), Some(max_v), Some(avg_v), Some(med_v), hist)
    };

    ColumnStats {
        col,
        row_count: rows.len(),
        null_count,
        distinct_count: distinct.len(),
        min_num,
        max_num,
        avg,
        median,
        histogram,
    }
}

/// Normalizes a numeric cell value to `[0.0, 1.0]` for Sequential or `[-1.0, 1.0]` for Diverging.
#[must_use]
pub fn heatmap_intensity(value: f64, min_v: f64, max_v: f64, mode: HeatmapMode) -> f32 {
    if !value.is_finite() || (max_v - min_v).abs() < f64::EPSILON {
        return 0.0;
    }
    match mode {
        HeatmapMode::Off => 0.0,
        HeatmapMode::Sequential => ((value - min_v) / (max_v - min_v)).clamp(0.0, 1.0) as f32,
        HeatmapMode::Diverging => {
            let mid = (min_v + max_v) * 0.5;
            let half = (max_v - min_v) * 0.5;
            ((value - mid) / half).clamp(-1.0, 1.0) as f32
        }
    }
}

/// 10 built-in selection aggregators shown in the grid status bar (`P3-10`).
#[derive(Debug, Clone, PartialEq)]
pub struct SelectionAggregates {
    pub rows: usize,
    pub cols: usize,
    pub count: usize,
    pub count_nums: usize,
    pub sum: Option<f64>,
    pub avg: Option<f64>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub median: Option<f64>,
    /// Coefficient of variation (`stddev / |mean|`, percentage ratio).
    pub cv: Option<f64>,
}

/// Computes all 10 selection aggregators over the selected `(row_indices, col_indices)` block.
#[must_use]
pub fn aggregate_selection(
    store: &ChunkedColumnStore,
    row_indices: &[usize],
    col_indices: &[usize],
) -> SelectionAggregates {
    let mut count = 0usize;
    let mut nums = Vec::new();
    for &r in row_indices {
        for &c in col_indices {
            if !store.is_null(r, c) {
                count += 1;
                if let Some(n) = store.cell_as_f64(r, c) {
                    nums.push(n);
                }
            }
        }
    }
    nums.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let count_nums = nums.len();
    if nums.is_empty() {
        return SelectionAggregates {
            rows: row_indices.len(),
            cols: col_indices.len(),
            count,
            count_nums: 0,
            sum: None,
            avg: None,
            min: None,
            max: None,
            median: None,
            cv: None,
        };
    }

    let sum: f64 = nums.iter().sum();
    let avg = sum / count_nums as f64;
    let min = nums[0];
    let max = nums[count_nums - 1];
    let median = compute_median(&nums);
    let cv = if avg.abs() > f64::EPSILON && count_nums > 1 {
        let var: f64 = nums.iter().map(|v| (v - avg).powi(2)).sum::<f64>() / count_nums as f64;
        Some(var.sqrt() / avg.abs())
    } else {
        None
    };

    SelectionAggregates {
        rows: row_indices.len(),
        cols: col_indices.len(),
        count,
        count_nums,
        sum: Some(sum),
        avg: Some(avg),
        min: Some(min),
        max: Some(max),
        median: Some(median),
        cv,
    }
}

fn compute_median(sorted: &[f64]) -> f64 {
    let n = sorted.len();
    if n == 0 {
        return 0.0;
    }
    if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (sorted[n / 2 - 1] + sorted[n / 2]) * 0.5
    }
}

fn build_histogram(sorted: &[f64], min_v: f64, max_v: f64, buckets: usize) -> Vec<(f64, u64)> {
    let span = max_v - min_v;
    if span <= f64::EPSILON || buckets == 0 {
        return vec![(max_v, sorted.len() as u64)];
    }
    let mut counts = vec![0u64; buckets];
    for &v in sorted {
        let ratio = ((v - min_v) / span).clamp(0.0, 0.999_999);
        let idx = (ratio * buckets as f64) as usize;
        if let Some(c) = counts.get_mut(idx) {
            *c += 1;
        }
    }
    counts
        .into_iter()
        .enumerate()
        .map(|(i, c)| (min_v + span * ((i + 1) as f64 / buckets as f64), c))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rudmes_core::{ColumnMeta, SqlValue};

    #[test]
    fn computes_stats_and_ten_aggregators() {
        let cols = vec![ColumnMeta::new("amount", "numeric", true, false, 0)];
        let mut store = ChunkedColumnStore::new(cols);
        let _ = store.push_rows(&[
            vec![SqlValue::F64(10.0)],
            vec![SqlValue::F64(20.0)],
            vec![SqlValue::Null],
            vec![SqlValue::F64(30.0)],
        ]);
        let rows = [0, 1, 2, 3];
        let agg = aggregate_selection(&store, &rows, &[0]);
        assert_eq!(agg.rows, 4);
        assert_eq!(agg.cols, 1);
        assert_eq!(agg.count, 3);
        assert_eq!(agg.count_nums, 3);
        assert_eq!(agg.sum, Some(60.0));
        assert_eq!(agg.avg, Some(20.0));
        assert_eq!(agg.min, Some(10.0));
        assert_eq!(agg.max, Some(30.0));
        assert_eq!(agg.median, Some(20.0));
        assert!(agg.cv.is_some());

        let stats = compute_column_stats(&store, &rows, 0);
        assert_eq!(stats.null_count, 1);
        assert_eq!(stats.distinct_count, 3);
        assert!(!stats.histogram.is_empty());
    }
}
