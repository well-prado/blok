//! A replica hears of a workflow paused or resumed on another as that commits (BLOK-673), once it
//! has seen that the database passes notices on.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use blok_engine::{MetadataRecord, PAUSES, StudioMetadataStore};
use blok_store_sql::{ScratchDatabase, SqlKv, SqlStore};
use serde_json::json;

fn record(namespace: &str) -> MetadataRecord {
    MetadataRecord {
        namespace: namespace.to_owned(),
        key: "workflows/hello@1".to_owned(),
        value: json!({ "by": "Ana" }),
        updated_at_ms: 1,
    }
}

/// What `store` says once it is no longer `than`.
async fn other(store: &SqlStore, than: Option<u64>) -> Option<u64> {
    for _ in 0..500 {
        if store.pauses_heard() != than {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    store.pauses_heard()
}

#[tokio::test]
async fn a_pause_is_heard_on_the_other_replica_when_dsn_configured() {
    let Ok(server) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let name = format!("blok_pause_news_{}", std::process::id());
    let db = ScratchDatabase::create(&server, &name).await.unwrap();
    let here = SqlStore::connect(db.url()).await.unwrap();
    let there = Arc::new(SqlStore::connect(db.url()).await.unwrap());
    let kv = Arc::new(SqlKv::new(Arc::clone(&there), None, 0));
    kv.start(Some(db.url()));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(there.pauses_heard(), None, "nothing proved it hears");
    let within = Duration::from_secs(5);
    assert!(there.hears_itself(db.url(), within).await.unwrap());

    let first = other(&there, None).await;
    assert!(first.is_some());
    here.put(&record("notes")).await.unwrap();
    here.put(&record(PAUSES)).await.unwrap();
    let paused = other(&there, first).await;
    assert_eq!(paused, first.map(|n| n + 1), "only a pause is told");
    assert!(here.delete(PAUSES, "workflows/hello@1").await.unwrap());
    assert_eq!(other(&there, paused).await, paused.map(|n| n + 1));
    assert_eq!(here.pauses_heard(), None, "this one listens to nothing");
    drop((kv, here, there));
    db.drop_database().await.unwrap();
}
