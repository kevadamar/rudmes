//! Live PostgreSQL conformance test (`cargo test -p rudmes-driver-postgres -- --ignored`).

use rudmes_core::{DataSourceConfig, DialectId, SecretString, TlsMode};
use rudmes_driver::{ConnectContext, DatabaseDriver, run_driver_conformance};
use rudmes_driver_postgres::PostgresDriver;
use rudmes_introspect::IntrospectionOrchestrator;
use rudmes_storage::CatalogStore;

#[tokio::test]
#[ignore = "requires local PostgreSQL via RUDMES_TEST_PG_PORT or 127.0.0.1:5432"]
async fn postgres_live_conformance_and_introspection() {
    let port: u16 = std::env::var("RUDMES_TEST_PG_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(5432);
    let password = std::env::var("RUDMES_TEST_PG_PASSWORD")
        .unwrap_or_else(|_| "rudmes_dev_password".to_string());

    let mut cfg = DataSourceConfig::new("live-pg", DialectId::PostgreSql);
    cfg.host = Some("127.0.0.1".into());
    cfg.port = Some(port);
    cfg.database = Some("rudmes_test".into());
    cfg.username = Some("rudmes".into());
    cfg.tls_mode = TlsMode::Disable;

    let driver = PostgresDriver::new();
    let session = driver
        .connect(ConnectContext {
            config: cfg.clone(),
            password: Some(SecretString::new(password)),
            ssh_secret: None,
            effective_host: "127.0.0.1".into(),
            effective_port: port,
            host_key_prompt: None,
        })
        .await
        .expect("connect to live PostgreSQL");

    run_driver_conformance(&driver, session.as_ref(), "public")
        .await
        .expect("PostgreSQL conformance suite failed");

    let catalog = CatalogStore::open_in_memory().expect("open catalog");
    let orch = IntrospectionOrchestrator::new(catalog.clone());
    let _ = orch
        .introspect_all(&cfg, &driver, session.as_ref())
        .await
        .expect("introspect PostgreSQL");

    session.close().await.expect("close PostgreSQL");
}
