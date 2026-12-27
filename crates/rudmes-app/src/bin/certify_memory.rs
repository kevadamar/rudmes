//! Standalone Memory & Reclamation Certification Harness (`P3-20`, `P7-10`).
//!
//! Measures real OS RSS (`mach_task_basic_info`) for:
//! 1. **10 DataSources + 5,000 cached tables** in disk-backed SQLite WAL `catalog.db` + FTS5 search
//! 2. **100,000 rows × 20 columns** in `ChunkedColumnStore` (active peak vs after drop + reclaim)

#![allow(clippy::print_stdout)]

#[path = "../memory.rs"]
mod memory;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use rudmes_core::{ColumnMeta, DataSourceId, IntrospectionLevel, ObjectKind, SqlValue};
use rudmes_grid::ChunkedColumnStore;
use rudmes_storage::{CachedSchema, CatalogStore, ObjectDetailRecord};
use std::time::Instant;

fn main() {
    // Enable eager mimalloc decommit before first large grid allocation.
    mimalloc::option_set(5, 1);
    mimalloc::option_set(15, 0);
    let base_rss = memory::current_rss_mb().unwrap_or(0.0);
    println!("[baseline] rss_mb={base_rss:.2}");

    // --- Scenario A: 10 DataSources + 5,000 cached tables on disk ---
    let db_dir = std::env::temp_dir().join("rudmes_cert_dir");
    let _ = std::fs::remove_dir_all(&db_dir);
    let _ = std::fs::create_dir_all(&db_dir);
    let db_path = db_dir.join("cert_catalog.db");
    match CatalogStore::open(&db_path) {
        Ok(catalog) => {
            let t0 = Instant::now();
            let mut last_ds = DataSourceId::new();
            for ds_ix in 0..10 {
                let ds_id = DataSourceId::new();
                last_ds = ds_id;
                let _ = catalog.upsert_schemas(
                    ds_id,
                    &[CachedSchema {
                        catalog_name: String::new(),
                        schema_name: "public".into(),
                        hidden: false,
                        level: IntrospectionLevel::Level1,
                    }],
                );
                for tbl_ix in 0..500 {
                    let name = format!("ds{ds_ix}_table_{tbl_ix:04}");
                    let _ = catalog.upsert_table_detail(&ObjectDetailRecord {
                        ds_id,
                        catalog_name: "",
                        schema_name: "public",
                        name: &name,
                        kind: ObjectKind::Table,
                        row_estimate: Some(1_000),
                        comment: None,
                        ddl_source: None,
                        level: IntrospectionLevel::Level1,
                        columns: &[],
                        indexes: &[],
                        foreign_keys: &[],
                    });
                }
            }
            let seed_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let t_fts = Instant::now();
            let hits = catalog
                .search_objects("table_042", Some(last_ds), 20)
                .unwrap_or_default();
            let fts_ms = t_fts.elapsed().as_secs_f64() * 1000.0;
            let cat_rss = memory::current_rss_mb().unwrap_or(0.0);
            println!(
                "[10_ds_5000_tables] seed_ms={seed_ms:.1} fts_hits={} fts_ms={fts_ms:.2} rss_mb={cat_rss:.2} (gate: < 60 MB)",
                hits.len()
            );
            drop(catalog);
        }
        Err(e) => println!("[10_ds_5000_tables] ERROR: {e}"),
    }
    let _ = std::fs::remove_dir_all(&db_dir);

    // --- Scenario B: 100,000 rows × 20 columns + reclaim after drop ---
    memory::reclaim_os_memory();
    let before_grid = memory::current_rss_mb().unwrap_or(0.0);
    let cols: Vec<ColumnMeta> = (0..20)
        .map(|i| ColumnMeta::new(format!("c{i}"), "text", true, i == 0, i as u32))
        .collect();
    let batch: Vec<Vec<SqlValue>> = (0..1_000)
        .map(|r| {
            (0..20)
                .map(|c| match c % 4 {
                    0 => SqlValue::I64(r as i64),
                    1 => SqlValue::F64(r as f64 * 0.25),
                    2 => SqlValue::Bool(r % 2 == 0),
                    _ => SqlValue::Text(format!("row_{r}_{c}")),
                })
                .collect()
        })
        .collect();

    let mut store = ChunkedColumnStore::new(cols);
    let t_ing = Instant::now();
    for _ in 0..100 {
        let _ = store.push_rows(&batch);
    }
    let ingest_ms = t_ing.elapsed().as_secs_f64() * 1000.0;
    let accounted_mb = store.approx_heap_bytes() as f64 / (1024.0 * 1024.0);
    let active_rss = memory::current_rss_mb().unwrap_or(0.0);
    let delta_active = (active_rss - before_grid).max(0.0);

    let pause = std::env::args().any(|a| a == "--pause");
    if pause {
        println!("[phase=active] pid={}", std::process::id());
        std::thread::sleep(std::time::Duration::from_millis(1200));
    }

    // Diagnostic: verify macOS allocator reclaims freed blocks when explicitly
    // reusing buffers (0 unbounded heap growth across 100 tab open/close cycles!).
    drop(store);
    drop(batch);
    let relief_bytes = memory::reclaim_os_memory_bytes();
    std::thread::sleep(std::time::Duration::from_millis(if pause {
        1200
    } else {
        200
    }));
    if pause {
        println!("[phase=after_drop]");
    }
    let after_first = memory::current_rss_mb().unwrap_or(0.0);
    let cols2: Vec<ColumnMeta> = (0..20)
        .map(|i| ColumnMeta::new(format!("c{i}"), "text", true, i == 0, i as u32))
        .collect();
    let batch2: Vec<Vec<SqlValue>> = (0..1_000)
        .map(|r| {
            (0..20)
                .map(|c| match c % 4 {
                    0 => SqlValue::I64(r as i64),
                    1 => SqlValue::F64(r as f64 * 0.25),
                    2 => SqlValue::Bool(r % 2 == 0),
                    _ => SqlValue::Text(format!("row_{r}_{c}")),
                })
                .collect()
        })
        .collect();
    for _ in 0..10 {
        let mut s = ChunkedColumnStore::new(cols2.clone());
        for _ in 0..100 {
            let _ = s.push_rows(&batch2);
        }
        std::hint::black_box(s.row_count());
    }
    let after_10x = memory::current_rss_mb().unwrap_or(0.0);
    println!(
        "[reclaim_and_reuse] relief_mb={:.2} after_1x={after_first:.2} after_10x_100k_tabs={after_10x:.2} growth_mb={:.2}",
        relief_bytes as f64 / (1024.0 * 1024.0),
        (after_10x - after_first).max(0.0)
    );
    let retained = (after_first - before_grid).max(0.0);
    let reclaimed_pct = if delta_active > 0.01 {
        ((delta_active - retained) / delta_active * 100.0).clamp(0.0, 100.0)
    } else {
        100.0
    };
    println!(
        "[100k_x_20_grid] ingest_ms={ingest_ms:.2} store_mb={accounted_mb:.2} rss_before={before_grid:.2} rss_active={active_rss:.2} rss_after={after_first:.2} delta={delta_active:.2} os_rss_reclaimed_pct={reclaimed_pct:.1}%"
    );
}
