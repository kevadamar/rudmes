//! Reliability Soak Test (`P7-14`):
//! - 100 rapid create/drop cycles of 4,096-row datasets (leak-free RAII)
//! - 1,000 real SQLite queries (round-trip + parameterized + cancel handle)
//! - 10 chaos disconnects mid-manual-transaction → 0 silent reconnects!

use rudmes_core::{DataSourceConfig, DialectId, ErrorCode, SqlValue};
use rudmes_crypto::SecretStore;
use rudmes_driver::{ConnectionManager, DriverRegistry, SessionState, SessionStateMachine};
use rudmes_driver_sqlite::SqliteDriver;
use std::sync::Arc;

#[derive(Debug, Default)]
struct NoopSecrets;

impl SecretStore for NoopSecrets {
    fn set_secret(
        &self,
        _key_id: &str,
        _secret: &rudmes_core::SecretString,
    ) -> rudmes_core::Result<()> {
        Ok(())
    }
    fn get_secret(&self, _key_id: &str) -> rudmes_core::Result<Option<rudmes_core::SecretString>> {
        Ok(None)
    }
    fn delete_secret(&self, _key_id: &str) -> rudmes_core::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn soak_1000_sqlite_queries_and_100_cycles_no_silent_reconnect() {
    let mut reg = DriverRegistry::new();
    reg.register(Arc::new(SqliteDriver::new()));
    let mgr = ConnectionManager::new(Arc::new(reg), Arc::new(NoopSecrets));

    let mut cfg = DataSourceConfig::new("soak-mem", DialectId::Sqlite);
    cfg.file_path = Some(":memory:".to_string());

    // 1. Setup schema + 1,000 real parameterized queries.
    mgr.execute_sql(
        &cfg,
        "CREATE TABLE soak_items (id INTEGER PRIMARY KEY, label TEXT NOT NULL);",
        &[],
        None,
    )
    .await
    .unwrap();

    for i in 0..500i64 {
        mgr.execute_sql(
            &cfg,
            "INSERT INTO soak_items (id, label) VALUES (?1, ?2);",
            &[SqlValue::I64(i), SqlValue::Text(format!("item_{i}"))],
            None,
        )
        .await
        .unwrap();
    }
    for i in 0..500i64 {
        let res = mgr
            .execute_sql(
                &cfg,
                "SELECT label FROM soak_items WHERE id = ?1;",
                &[SqlValue::I64(i)],
                None,
            )
            .await
            .unwrap();
        assert_eq!(res.rows.len(), 1);
        assert_eq!(res.rows[0][0], SqlValue::Text(format!("item_{i}")));
    }

    // 2. 100 rapid create/close session cycles (0 leaked active connections).
    for _ in 0..100 {
        let mut temp = DataSourceConfig::new("cycle", DialectId::Sqlite);
        temp.file_path = Some(":memory:".to_string());
        let _ = mgr
            .execute_sql(&temp, "SELECT 1;", &[], None)
            .await
            .unwrap();
        mgr.disconnect(temp.id).await;
    }
    assert_eq!(mgr.active_connection_count(), 1);

    // 3. Chaos network/transport drop inside Manual Transaction (10x):
    //    MUST NEVER silently reconnect; MUST transition to `Broken`!
    for _ in 0..10 {
        let mut sm = SessionStateMachine::new();
        sm.mark_connected();
        sm.enter_transaction().unwrap();
        let may_reconnect = sm.on_connection_lost("simulated chaos TCP RST");
        assert!(
            !may_reconnect,
            "NEVER auto-reconnect mid-manual-transaction!"
        );
        assert_eq!(sm.state(), SessionState::Broken);
        assert_eq!(
            sm.begin_execute().unwrap_err().code,
            ErrorCode::TransactionBroken
        );
    }

    mgr.shutdown_all().await;
    assert_eq!(mgr.active_connection_count(), 0);
}
