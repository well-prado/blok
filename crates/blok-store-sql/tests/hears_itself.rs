//! `serve` checks at boot that its `LISTEN` hears what its pool sends (BLOK-409).
#![allow(clippy::unwrap_used)]

use std::time::Duration;

use blok_store_sql::SqlStore;

#[tokio::test]
async fn a_store_hears_itself_past_the_pooler_and_not_through_it_when_dsn_configured() {
    let Ok(direct) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let within = Duration::from_secs(3);
    let store = SqlStore::connect(&direct).await.unwrap();
    assert!(store.hears_itself(&direct, within).await.unwrap());
    // A pgbouncer in transaction mode in front of the same database.
    let Ok(pooled) = std::env::var("BLOK_TEST_POOLED_POSTGRES_URL") else {
        return;
    };
    let behind = SqlStore::connect(&pooled).await.unwrap();
    assert!(!behind.hears_itself(&pooled, within).await.unwrap());
    assert!(behind.hears_itself(&direct, within).await.unwrap());
}
