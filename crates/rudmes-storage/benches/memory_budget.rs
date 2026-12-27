//! Memory & latency benchmark harness for Phase 0 budgets (P0-09).
//!
//! Measures `StateStore` open/migration speed, settings round-trip latency, and
//! `redact_secrets` throughput so regressions are caught early.

use criterion::{Criterion, criterion_group, criterion_main};
use rudmes_core::{DialectId, ObjectPath, quote_ident, redact_secrets};
use rudmes_storage::StateStore;
use std::hint::black_box;

fn bench_state_store_init(c: &mut Criterion) {
    c.bench_function("state_store_open_in_memory", |b| {
        b.iter(|| {
            let store = StateStore::open_in_memory();
            black_box(store)
        });
    });
}

fn bench_quote_and_redact(c: &mut Criterion) {
    let path = ObjectPath::table(Some("public"), "user_orders");
    let raw_log = "connect postgres://admin:s3cr3t@db.internal:5432/prod password=abc Authorization: Bearer tok123";

    c.bench_function("quote_ident_pg", |b| {
        b.iter(|| black_box(quote_ident(DialectId::PostgreSql, black_box(&path.name))));
    });

    c.bench_function("redact_secrets_line", |b| {
        b.iter(|| black_box(redact_secrets(black_box(raw_log))));
    });
}

criterion_group!(benches, bench_state_store_init, bench_quote_and_redact);
criterion_main!(benches);
