//! Live integration test against SQL Server / Azure SQL Edge (`P6-18`, run with `--ignored`).

use rudmes_core::{DataSourceConfig, DialectId, IntrospectionLevel, SecretString, TlsMode};
use rudmes_driver::{ConnectContext, DatabaseDriver};
use rudmes_driver_mssql::MsSqlDriver;

#[tokio::test]
#[ignore = "Requires local SQL Server / Azure SQL Edge via RUDMES_TEST_MSSQL_PORT or 127.0.0.1:1433"]
async fn live_mssql_smoke_introspect_and_readonly() {
    let port: u16 = std::env::var("RUDMES_TEST_MSSQL_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(1433);
    let password = std::env::var("RUDMES_TEST_MSSQL_PASSWORD")
        .unwrap_or_else(|_| "Rudmes_Test_Pass_123!".to_string());

    let mut cfg = DataSourceConfig::new("Docker MSSQL", DialectId::MsSql);
    cfg.host = Some("127.0.0.1".into());
    cfg.port = Some(port);
    cfg.database = Some("master".into());
    cfg.username = Some("sa".into());
    cfg.tls_mode = TlsMode::Disable;

    let drv = MsSqlDriver::new();
    let session = drv
        .connect(ConnectContext {
            config: cfg,
            password: Some(SecretString::new(password)),
            ssh_secret: None,
            effective_host: "127.0.0.1".into(),
            effective_port: port,
            host_key_prompt: None,
        })
        .await
        .expect("connect to local SQL Server / Azure SQL Edge");

    let ping = session.ping().await.expect("ping mssql");
    assert!(
        ping.server_version.contains("Microsoft"),
        "unexpected version: {}",
        ping.server_version
    );

    let _ = session
        .execute(
            "IF OBJECT_ID('dbo.rudmes_smoke', 'U') IS NULL CREATE TABLE dbo.rudmes_smoke (id INT PRIMARY KEY, name NVARCHAR(100))",
            &[],
        )
        .await
        .expect("create table");
    let _ = session
        .execute(
            "DELETE FROM dbo.rudmes_smoke; INSERT INTO dbo.rudmes_smoke (id, name) VALUES (1, N'Ayu')",
            &[],
        )
        .await
        .expect("insert row");
    let res = session
        .execute("SELECT id, name FROM dbo.rudmes_smoke", &[])
        .await
        .expect("select row");
    assert_eq!(res.rows.len(), 1);

    let objs = drv
        .introspector()
        .list_objects(session.as_ref(), "dbo", IntrospectionLevel::Level1)
        .await
        .expect("list dbo tables");
    assert!(objs.iter().any(|o| o.name == "rudmes_smoke"));

    session.set_read_only(true).await.expect("set read only");
    assert!(
        session
            .execute("DROP TABLE dbo.rudmes_smoke", &[])
            .await
            .is_err()
    );

    session.set_read_only(false).await.expect("unset read only");
    let _ = session
        .execute("DROP TABLE IF EXISTS dbo.rudmes_smoke", &[])
        .await;
    session.close().await.expect("close");
}
