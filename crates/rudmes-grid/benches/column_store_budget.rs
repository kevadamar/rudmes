//! Benchmark validating `ChunkedColumnStore` memory & ingestion speed (`P3-01`, `P3-20`).

use criterion::{Criterion, criterion_group, criterion_main};
use rudmes_core::{ColumnMeta, SqlValue};
use rudmes_grid::ChunkedColumnStore;
use std::hint::black_box;

fn bench_ingest_100k_x_20(c: &mut Criterion) {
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

    c.bench_function("chunked_store_100k_x_20_ingest", |b| {
        b.iter(|| {
            let mut store = ChunkedColumnStore::new(cols.clone());
            for _ in 0..100 {
                black_box(store.push_rows(&batch));
            }
            black_box(store.approx_heap_bytes())
        });
    });
}

criterion_group!(benches, bench_ingest_100k_x_20);
criterion_main!(benches);
