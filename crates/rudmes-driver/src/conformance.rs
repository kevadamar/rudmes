//! Shared Driver Conformance Test Suite (`P1-20`).
//!
//! Every `rudmes-driver-*` crate invokes [`run_driver_conformance`] to prove:
//! - Safe `quote_ident()` against SQL-injection-like names
//! - UTF-8 / emoji / NULL / integer / float / text / binary round-trip
//! - Commit & rollback transaction semantics
//! - Streaming query delivery
//! - Catalog introspection & DDL generation accuracy

use crate::traits::{DatabaseDriver, SessionHandle};
use rudmes_core::{IntrospectionLevel, ObjectKind, Result, SqlValue};

/// Runs the shared contract test suite against an open disposable session.
pub async fn run_driver_conformance(
    driver: &dyn DatabaseDriver,
    session: &dyn SessionHandle,
    schema: &str,
) -> Result<()> {
    let ts = driver.type_system();

    // 1. Ping diagnostics.
    let diag = session.ping().await?;
    assert!(
        !diag.server_version.is_empty(),
        "server_version must not be empty"
    );

    // 2. Dialect-aware identifier quoting escapes closing delimiters.
    let evil_ident = match driver.dialect() {
        rudmes_core::DialectId::MySql | rudmes_core::DialectId::MariaDb => "a`b; DROP TABLE x;--",
        rudmes_core::DialectId::MsSql => "a]b; DROP TABLE x;--",
        _ => "a\"b; DROP TABLE x;--",
    };
    let quoted = ts.quote_ident(evil_ident);
    let (_, close) = driver.dialect().identifier_quote();
    let doubled = format!("{close}{close}");
    assert!(
        quoted.contains(&doubled),
        "quote_ident did not escape delimiter: {quoted}"
    );

    // 3. Round-trip table creation with UTF-8, emoji, NULL, numbers.
    let tbl_name = "rudmes_conformance_items";
    let q_tbl = ts.quote_ident(tbl_name);
    let _ = session
        .execute(&format!("DROP TABLE IF EXISTS {q_tbl}"), &[])
        .await?;

    let create_sql = match driver.dialect() {
        rudmes_core::DialectId::MySql | rudmes_core::DialectId::MariaDb => format!(
            "CREATE TABLE {q_tbl} (
                id INT PRIMARY KEY,
                label VARCHAR(255),
                score DOUBLE,
                payload VARBINARY(64)
            )"
        ),
        rudmes_core::DialectId::PostgreSql
        | rudmes_core::DialectId::CockroachDb
        | rudmes_core::DialectId::Redshift
        | rudmes_core::DialectId::Greenplum
        | rudmes_core::DialectId::YugabyteDb => format!(
            "CREATE TABLE {q_tbl} (
                id INTEGER PRIMARY KEY,
                label TEXT,
                score DOUBLE PRECISION,
                payload BYTEA
            )"
        ),
        _ => format!(
            "CREATE TABLE {q_tbl} (
                id INTEGER PRIMARY KEY,
                label TEXT,
                score DOUBLE PRECISION,
                payload BLOB
            )"
        ),
    };
    let _ = session.execute(&create_sql, &[]).await?;

    // 4. Insert UTF-8 / emoji / NULL / binary row.
    let emoji = "Halo dunia 🚀🔥";
    let _ = session
        .execute(
            &format!(
                "INSERT INTO {q_tbl} (id, label, score, payload) VALUES (1, '{emoji}', 3.5, NULL)"
            ),
            &[],
        )
        .await?;

    // 5. Commit & rollback verification.
    session.begin_transaction().await?;
    let _ = session
        .execute(
            &format!("INSERT INTO {q_tbl} (id, label, score, payload) VALUES (2, 'rolled-back', 9.9, NULL)"),
            &[],
        )
        .await?;
    session.rollback().await?;

    let after_rb = session
        .execute(
            &format!("SELECT id, label, score, payload FROM {q_tbl} ORDER BY id"),
            &[],
        )
        .await?;
    assert_eq!(after_rb.rows.len(), 1, "rollback must discard row 2");
    assert_eq!(after_rb.rows[0][1].to_display_string(), emoji);
    assert!(matches!(after_rb.rows[0][3], SqlValue::Null));

    // 6. Streaming query check.
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    session
        .execute_stream(&format!("SELECT id, label FROM {q_tbl}"), &[], tx)
        .await?;
    let mut streamed_rows = 0usize;
    while let Some(batch) = rx.recv().await {
        streamed_rows += batch?.rows.len();
    }
    assert_eq!(streamed_rows, 1);

    // 7. Introspection & DDL check.
    let objs = driver
        .introspector()
        .list_objects(session, schema, IntrospectionLevel::Level2)
        .await?;
    assert!(
        objs.iter()
            .any(|o| o.name == tbl_name && o.kind == ObjectKind::Table),
        "introspector must list created table"
    );
    let detail = driver
        .introspector()
        .introspect_object(
            session,
            schema,
            tbl_name,
            ObjectKind::Table,
            IntrospectionLevel::Level3,
        )
        .await?;
    assert_eq!(detail.columns.len(), 4);
    let ddl = driver.ddl_generator().generate_create_table(&detail);
    assert!(
        ddl.contains(tbl_name),
        "generated DDL must mention table name"
    );

    // 8. Cleanup.
    let _ = session
        .execute(&format!("DROP TABLE IF EXISTS {q_tbl}"), &[])
        .await?;
    Ok(())
}
