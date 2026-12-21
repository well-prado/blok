//! A queue job is handed to one worker only, however many claim at once (CORE-21: each queue now
//! runs several jobs at once per replica, next to the other replicas).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use blok_engine::{DispatchItem, DispatchStatus, DispatchStore};
use blok_store_sql::SqlStore;
use serde_json::json;
use tokio::task::JoinSet;

const JOBS: u64 = 60;
const WORKERS: usize = 8;

/// `WORKERS` tasks spread over `stores` (one store per replica) claim from one queue at once.
async fn each_job_is_claimed_once(stores: Vec<Arc<SqlStore>>) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let queue = format!("claim-{nanos}");
    let mut all: Vec<String> = (0..JOBS).map(|i| format!("{queue}-{i:03}")).collect();
    for (i, id) in (0..JOBS).zip(&all) {
        let job = DispatchItem {
            id: id.clone(),
            queue: queue.clone(),
            payload: json!({}),
            status: DispatchStatus::Pending,
            claimed_by: None,
            lease_until_ms: None,
            attempts: 0,
            created_at_ms: i,
            ..DispatchItem::default()
        };
        stores[0].enqueue(&job).await.unwrap();
    }
    let mut tasks = JoinSet::new();
    for w in 0..WORKERS {
        let store = Arc::clone(&stores[w % stores.len()]);
        let queue = queue.clone();
        tasks.spawn(async move {
            let mut got = Vec::new();
            // `None` also means it lost every race of a round: the drain below takes the rest.
            while let Some(job) = store
                .claim_next(&queue, &format!("w{w}"), 60_000, 1_000)
                .await
                .unwrap()
            {
                got.push(job.id);
            }
            got
        });
    }
    let mut claimed: Vec<String> = tasks.join_all().await.concat();
    while let Some(job) = stores[0]
        .claim_next(&queue, "drain", 60_000, 1_000)
        .await
        .unwrap()
    {
        claimed.push(job.id);
    }
    claimed.sort();
    all.sort();
    assert_eq!(claimed, all, "a job was claimed twice or never");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_hands_each_job_to_one_worker() {
    let store = SqlStore::in_memory_sqlite().await.unwrap();
    each_job_is_claimed_once(vec![Arc::new(store)]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn postgres_hands_each_job_to_one_worker_across_replicas_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let a = SqlStore::connect(&dsn).await.unwrap();
    let b = SqlStore::connect(&dsn).await.unwrap();
    each_job_is_claimed_once(vec![Arc::new(a), Arc::new(b)]).await;
}
