//! `queue/enqueue@1`: a job put off with `delay` is not claimed before it is due, the same id
//! enqueues once, and inside a `transaction` block the job rolls back with the block. On SQLite,
//! and on Postgres when `BLOK_TEST_POSTGRES_URL` is set.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use blok_domain::Workflow;
use blok_engine::{DispatchStore, Engine, EngineBuilder, RunJournal, SqlGateway};
use blok_store_sql::SqlStore;
use serde_json::{Value, json};

fn now_ms() -> u64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    u64::try_from(since.unwrap().as_millis()).unwrap()
}

fn workflow(steps: &Value) -> Workflow {
    serde_json::from_value(json!({ "name": "jobs", "version": "1.0.0", "steps": steps })).unwrap()
}

fn enqueue(name: &str, inputs: &Value) -> Value {
    json!({ "name": name, "node": "queue/enqueue@1", "inputs": inputs })
}

fn engine(store: &Arc<SqlStore>, wf: Workflow) -> Engine {
    EngineBuilder::new()
        .journal(Arc::clone(store) as Arc<dyn RunJournal>)
        .sql(Arc::clone(store) as Arc<dyn SqlGateway>)
        .workflow("workflows/jobs@1", wf)
        .build()
        .map_err(|p| p.join("; "))
        .unwrap()
        .0
}

async fn claimed(store: &SqlStore, queue: &str, at_ms: u64) -> Option<Value> {
    // A day's lease: a job claimed now is still held when the test looks an hour ahead.
    let job = store
        .claim_next(queue, "w", 86_400_000, at_ms)
        .await
        .unwrap();
    job.map(|j| j.payload)
}

async fn scenarios(store: Arc<SqlStore>, tag: &str) {
    let q = format!("{tag}-{}", now_ms());
    let wf = workflow(&json!([
        enqueue("now", &json!({ "queue": q, "payload": { "n": 1 } })),
        enqueue(
            "later",
            &json!({ "queue": q, "payload": { "n": 2 }, "delay": "1h" })
        ),
        enqueue(
            "again",
            &json!({ "queue": q, "payload": { "n": 3 }, "id": "${now.jobId}" })
        ),
    ]));
    let out = engine(&store, wf)
        .call("workflows/jobs@1", json!({}))
        .await
        .unwrap();
    assert_eq!(out["enqueued"], false, "the same id enqueues once: {out}");

    let now = now_ms();
    assert_eq!(claimed(&store, &q, now).await, Some(json!({ "n": 1 })));
    assert_eq!(
        claimed(&store, &q, now).await,
        None,
        "the delayed job is not due"
    );
    assert_eq!(
        claimed(&store, &q, now + 3_600_001).await,
        Some(json!({ "n": 2 }))
    );

    let rolled = format!("{q}-tx");
    let wf = workflow(&json!([{ "transaction": "send", "steps": [
        enqueue("job", &json!({ "queue": rolled })),
        { "fail": "nope" }
    ] }]));
    let err = engine(&store, wf)
        .call("workflows/jobs@1", json!({}))
        .await
        .unwrap_err();
    assert_eq!(err.code, "nope");
    assert_eq!(
        claimed(&store, &rolled, now_ms()).await,
        None,
        "rolled back with its block"
    );
}

#[tokio::test]
async fn delayed_jobs_wait_enqueue_once_and_roll_back_on_sqlite() {
    let dir = std::env::temp_dir().join(format!("blok-jobs-{}-{}", std::process::id(), now_ms()));
    std::fs::create_dir_all(&dir).unwrap();
    let url = format!("sqlite://{}?mode=rwc", dir.join("jobs.sqlite").display());
    scenarios(Arc::new(SqlStore::connect(&url).await.unwrap()), "sq").await;
}

#[tokio::test]
async fn delayed_jobs_wait_enqueue_once_and_roll_back_on_postgres() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    scenarios(Arc::new(SqlStore::connect(&dsn).await.unwrap()), "pg").await;
}
