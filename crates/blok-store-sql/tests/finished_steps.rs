//! BLOK-744: a run that wakes reads the steps it finished in one query, not one query each, so
//! an old run does not cost more each time. On SQLite, and on Postgres when
//! `BLOK_TEST_POSTGRES_URL` is set.
#![allow(clippy::unwrap_used)]

use blok_engine::{Fence, RunFacts, RunJournal, RunLease, RunRecord, RunStatus};
use blok_store_sql::SqlStore;
use serde_json::{Value, json};

fn record(run_id: &str) -> RunRecord {
    RunRecord {
        run_id: run_id.to_owned(),
        workflow_id: "follow@1".to_owned(),
        plan_hash: None,
        status: RunStatus::Running,
        input: json!({}),
        auth: None,
        output: None,
        error: None,
        wakeup_step_key: None,
        wakeup_at_ms: None,
        run_key: None,
        parent_run_id: None,
        abandoned: None,
        retry_of: None,
        cancel: None,
        waited_ms: 0,
        created_at_ms: 1,
        updated_at_ms: 1,
        lease: RunLease {
            owner: Some("me".to_owned()),
            generation: 1,
            attempt: 1,
            lease_until_ms: Some(u64::MAX >> 2),
            next_at_ms: None,
        },
        facts: RunFacts::default(),
    }
}

async fn reads_whole_steps_up_to_its_limit(url: &str) {
    let store = SqlStore::connect(url).await.unwrap();
    let run_id = format!("finished-{}-{}", std::process::id(), url.len());
    store.start_run(&record(&run_id)).await.unwrap();
    let fence = Fence {
        run_id: run_id.clone(),
        generation: 1,
    };
    assert_eq!(store.finished_steps(&run_id, 100).await.unwrap(), []);
    // Ten stored bytes each, quotes and the two of `é` included.
    let steps: Vec<(String, Value)> = (0..5)
        .map(|i| (format!("s{i}"), json!("é234567")))
        .collect();
    store.save_steps(&fence, &steps).await.unwrap();
    assert_eq!(store.finished_steps(&run_id, 50).await.unwrap(), steps);
    assert_eq!(store.finished_steps(&run_id, 49).await.unwrap(), steps[..4]);
    assert_eq!(store.finished_steps(&run_id, 9).await.unwrap(), []);
}

#[tokio::test]
async fn sqlite_reads_whole_steps_up_to_its_limit() {
    let path = std::env::temp_dir().join(format!("blok-finished-{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&path);
    reads_whole_steps_up_to_its_limit(&format!("sqlite://{}?mode=rwc", path.display())).await;
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn postgres_reads_whole_steps_up_to_its_limit() {
    if let Ok(url) = std::env::var("BLOK_TEST_POSTGRES_URL") {
        reads_whole_steps_up_to_its_limit(&url).await;
    }
}
