//! Live integration test against ClickHouse HTTP Docker (`P6-18`, run with `--ignored`).

use rudmes_core::{DataSourceConfig, DialectId, TlsMode};
use rudmes_driver::{ConnectContext, DatabaseDriver};
use rudmes_driver_clickhouse::ClickHouseDriver;

#[tokio::test]
#[ignore = "Requires local ClickHouse HTTP server via RUDMES_TEST_CH_PORT or 127.0.0.1:8123"]
async fn live_clickhouse_smoke_introspect_and_readonly() {
    let port: u16 = std::env::var("RUDMES_TEST_CH_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(8123);
    let mut cfg = DataSourceConfig::new("Docker ClickHouse", DialectId::ClickHouse);
    cfg.host = Some("127.0.0.1".into());
    cfg.port = Some(port);
    cfg.database = Some("default".into());
    cfg.username = Some("default".into());
    cfg.tls_mode = TlsMode::Disable;

    let drv = ClickHouseDriver::new();
    let session = drv
        .connect(ConnectContext {
            config: cfg,
            password: None,
            ssh_secret: None,
            effective_host: "127.0.0.1".into(),
            effective_port: port,
            host_key_prompt: None,
        })
        .await
        .expect("connect to local ClickHouse");

    let ping = session.ping().await.expect("ping clickhouse");
    assert!(ping.server_version.starts_with("ClickHouse"));

    let _ = session
        .execute("CREATE TABLE IF NOT EXISTS ch_smoke (id UInt64, name String) ENGINE = MergeTree() ORDER BY id", &[])
        .await
        .expect("create table");
    let _ = session
        .execute("INSERT INTO ch_smoke VALUES (1, 'Ayu')", &[])
        .await
        .expect("insert row");
    let res = session
        .execute("SELECT id, name FROM ch_smoke", &[])
        .await
        .expect("select row");
    assert_eq!(res.rows.len(), 1);

    let objs = drv
        .introspector()
        .list_objects(
            session.as_ref(),
            "default",
            rudmes_core::IntrospectionLevel::Level1,
        )
        .await
        .expect("list tables");
    assert!(objs.iter().any(|o| o.name == "ch_smoke"));

    session.set_read_only(true).await.expect("set read only");
    assert!(session.execute("DROP TABLE ch_smoke", &[]).await.is_err());

    session.set_read_only(false).await.expect("unset read only");
    let _ = session.execute("DROP TABLE IF EXISTS ch_smoke", &[]).await;
    session.close().await.expect("close");
}
