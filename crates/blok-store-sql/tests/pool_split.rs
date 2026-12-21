//! BLOK-56: on Postgres, a step's transaction holds its connection while its node runs, so the
//! run journal (lease renewals included) must never wait for one. With every node connection held
//! by an open transaction, a journal read still answers at once. Runs with
//! `BLOK_TEST_POSTGRES_URL` (CI's Postgres step), skipped without it.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use blok_engine::{RunJournal, SqlGateway, SqlStatement};
use blok_store_sql::SqlStore;
use serde_json::json;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_journal_answers_while_slow_steps_hold_every_node_connection() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        eprintln!("skip: BLOK_TEST_POSTGRES_URL is not set");
        return;
    };
    let max = 4;
    let store = Arc::new(
        SqlStore::connect_with_max_connections(&dsn, max)
            .await
            .unwrap(),
    );
    let select: SqlStatement =
        serde_json::from_value(json!({ "sql": "SELECT 1 AS n", "params": [] })).unwrap();
    // One open step transaction for each connection the setting gives nodes: each holds its own
    // until it is dropped, as a node still running would.
    let mut held = Vec::new();
    for _ in 0..max {
        let (store, select) = (Arc::clone(&store), select.clone());
        held.push(tokio::spawn(async move {
            let tx = store.begin().await.unwrap();
            tx.run(&[select], false).await.unwrap();
            tokio::time::sleep(Duration::from_secs(10)).await;
            drop(tx);
        }));
    }
    tokio::time::sleep(Duration::from_millis(500)).await;

    let read = tokio::time::timeout(
        Duration::from_secs(3),
        store.get_step("run_pool_split", "step"),
    )
    .await;
    for task in &held {
        task.abort();
    }
    let got = read.expect("the journal waited for a node's transaction");
    assert_eq!(got.unwrap(), None);
    // The nodes keep every connection the setting gives; BLOK's own pool adds a quarter (one here).
    assert_eq!(store.pool_stats().unwrap().max, max + 1);
}

/// CLOUD-5: with workers BLOK's own pool grows to a connection per slot, never past the setting.
#[tokio::test]
async fn workers_raise_blok_s_own_pool_up_to_the_setting() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    for (max, workers, own) in [(10, 0, 2), (10, 3, 3), (10, 50, 10), (4, 9, 4), (1, 9, 1)] {
        let store = SqlStore::connect_for_workers(&dsn, max, workers)
            .await
            .unwrap();
        assert_eq!(
            store.pool_stats().unwrap().max,
            max + own,
            "BLOK_DB_POOL_MAX={max}, {workers} worker slots"
        );
        store.close().await;
    }
}
