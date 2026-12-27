//! Foreground UI 120 FPS (< 4 ms event budget) micro-benchmark gate (`P7-15`).

use rudmes_core::{ColumnMeta, SqlValue};
use rudmes_grid::ChunkedColumnStore;
use std::time::Instant;

#[test]
fn viewport_read_stays_well_under_4ms_on_100k_rows() {
    let cols: Vec<ColumnMeta> = (0..20)
        .map(|i| ColumnMeta::new(format!("c{i}"), "text", true, i == 0, i as u32))
        .collect();
    let batch: Vec<Vec<SqlValue>> = (0..1_000)
        .map(|r| {
            (0..20)
                .map(|c| match c % 4 {
                    0 => SqlValue::I64(r as i64),
                    1 => SqlValue::F64(r as f64 * 0.5),
                    2 => SqlValue::Bool(r % 2 == 0),
                    _ => SqlValue::Text(format!("val_{r}_{c}")),
                })
                .collect()
        })
        .collect();

    let mut store = ChunkedColumnStore::new(cols);
    for _ in 0..100 {
        let _ = store.push_rows(&batch);
    }
    assert_eq!(store.row_count(), 100_000);

    // Simulate scrolling near row 75,000 and reading a full 60×20 visible viewport.
    let t0 = Instant::now();
    let mut non_empty = 0usize;
    for r in 75_000..75_060 {
        for c in 0..20 {
            if !store.cell_display(r, c).is_empty() {
                non_empty += 1;
            }
        }
    }
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(non_empty, 1_200);
    assert!(
        elapsed_ms < 4.0,
        "120 FPS viewport read took {elapsed_ms:.3} ms (budget < 4.0 ms)"
    );
}
