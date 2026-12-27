//! Live integration test against MongoDB Docker (`P6-18`, run with `--ignored`).

use rudmes_core::{DataSourceConfig, DialectId, TlsMode};
use rudmes_driver::{ConnectContext, DatabaseDriver};
use rudmes_driver_mongo::MongoDriver;

#[tokio::test]
#[ignore = "Requires local MongoDB server via RUDMES_TEST_MONGO_PORT or 127.0.0.1:27017"]
async fn live_mongo_smoke_and_readonly_guard() {
    let port: u16 = std::env::var("RUDMES_TEST_MONGO_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(27017);
    let mut cfg = DataSourceConfig::new("Docker Mongo", DialectId::MongoDb);
    cfg.host = Some("127.0.0.1".into());
    cfg.port = Some(port);
    cfg.database = Some("rudmes_test".into());
    cfg.tls_mode = TlsMode::Disable;

    let drv = MongoDriver::new();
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
        .expect("connect to local MongoDB");

    let ping = session.ping().await.expect("ping mongo");
    assert!(ping.server_version.starts_with("MongoDB"));

    let _ = session
        .execute(
            r#"{"insert":"smoke","documents":[{"_id":"1","name":"Ayu"}]}"#,
            &[],
        )
        .await
        .expect("insert doc");
    let found = session
        .execute(r#"db.smoke.find({"_id":"1"})"#, &[])
        .await
        .expect("find doc");
    assert_eq!(found.rows.len(), 1);

    session.set_read_only(true).await.expect("set read only");
    let blocked = session.execute(r#"{"drop":"smoke"}"#, &[]).await;
    assert!(blocked.is_err());

    session.set_read_only(false).await.expect("unset read only");
    let _ = session.execute(r#"{"drop":"smoke"}"#, &[]).await;
    session.close().await.expect("close");
}
