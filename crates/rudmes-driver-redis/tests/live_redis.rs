//! Live integration test against Redis Docker (`P6-18`, run with `--ignored`).

use rudmes_core::{DataSourceConfig, DialectId, TlsMode};
use rudmes_driver::{ConnectContext, DatabaseDriver};
use rudmes_driver_redis::RedisDriver;

#[tokio::test]
#[ignore = "Requires local Redis server at 127.0.0.1:6379"]
async fn live_redis_smoke_and_readonly_guard() {
    let port: u16 = std::env::var("RUDMES_TEST_REDIS_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(6379);
    let mut cfg = DataSourceConfig::new("Docker Redis", DialectId::Redis);
    cfg.host = Some("127.0.0.1".into());
    cfg.port = Some(port);
    cfg.database = Some("0".into());
    cfg.tls_mode = TlsMode::Disable;

    let drv = RedisDriver::new();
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
        .expect("connect to local Redis");

    let ping = session.ping().await.expect("ping redis");
    assert!(ping.server_version.starts_with("Redis"));

    let _ = session
        .execute("SET rudmes:smoke:key \"hello world\"", &[])
        .await
        .expect("SET");
    let got = session
        .execute("GET rudmes:smoke:key", &[])
        .await
        .expect("GET");
    assert_eq!(got.rows[0][0].to_display_string(), "hello world");

    session.set_read_only(true).await.expect("set read only");
    let blocked = session.execute("DEL rudmes:smoke:key", &[]).await;
    assert!(blocked.is_err());

    session.set_read_only(false).await.expect("unset read only");
    let _ = session
        .execute("DEL rudmes:smoke:key", &[])
        .await
        .expect("DEL");
    session.close().await.expect("close");
}
