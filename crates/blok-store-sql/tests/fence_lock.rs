//! BLOK-101: on Postgres a fenced write locks the run's row, so a claim that lands while an old
//! holder appends its `started` event either waits for it or fences it out. Without the lock the
//! old holder's event could commit after the new holder counted the step's starts, and both would
//! send the effect with `ctx.stepStarts` 1 (`verify/tla/DurableRuns.tla`, config
//! `mutation-postgres-no-lock`). Runs when `BLOK_TEST_POSTGRES_URL` is set.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use blok_domain::CODE_LEASE_LOST;
use blok_engine::{RunEvent, RunEventKind, RunJournal, RunLease, RunRecord, RunStatus};
use blok_store_sql::SqlStore;
use serde_json::json;
use sqlx::Connection;

fn record(run_id: &str) -> RunRecord {
    RunRecord {
        run_id: run_id.to_owned(),
        workflow_id: "pay@1".to_owned(),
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
            owner: Some("old".to_owned()),
            generation: 1,
            attempt: 1,
            lease_until_ms: Some(u64::MAX >> 2),
            next_at_ms: None,
        },
        facts: blok_engine::RunFacts::default(),
    }
}

fn started(run_id: &str, generation: u64) -> RunEvent {
    RunEvent {
        run_id: run_id.to_owned(),
        generation,
        step_key: "pay".to_owned(),
        kind: RunEventKind::Started,
        at_ms: 2,
        detail: None,
    }
}

#[tokio::test]
async fn a_claim_in_flight_fences_out_the_old_holders_started_event() {
    fenced_out(false).await;
}

/// The same for the statement that also carries the run's deferred steps (BLOK-218).
#[tokio::test]
async fn a_claim_in_flight_fences_out_the_old_holders_steps_and_started_event() {
    fenced_out(true).await;
}

async fn fenced_out(with_steps: bool) {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let store = std::sync::Arc::new(SqlStore::connect(&dsn).await.unwrap());
    let run_id = unique(if with_steps {
        "fence-steps"
    } else {
        "fence-lock"
    });
    let lease = store.start_run(&record(&run_id)).await.unwrap();
    let generation = lease.generation;

    // A claim moves the run to the next generation and has not committed yet.
    let mut claim = sqlx::AnyConnection::connect(&dsn).await.unwrap();
    let mut tx = claim.begin().await.unwrap();
    sqlx::query("UPDATE blok_runs SET generation = generation + 1 WHERE run_id = $1")
        .bind(&run_id)
        .execute(&mut *tx)
        .await
        .unwrap();

    // The old holder appends its `started` event meanwhile: it must wait for the claim.
    let old = {
        let store = store.clone();
        let event = started(&run_id, generation);
        tokio::spawn(async move {
            if with_steps {
                let steps = [("id".to_owned(), json!({ "id": 1 }))];
                store.start_step(&steps, &event, false).await
            } else {
                store.append_event(&event).await
            }
        })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !old.is_finished(),
        "the old holder's insert did not wait for the claim"
    );
    tx.commit().await.unwrap();

    let err = tokio::time::timeout(Duration::from_secs(10), old)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(err.code, CODE_LEASE_LOST, "{err}");
    assert_eq!(
        store.count_step_starts(&run_id, "pay", &[]).await.unwrap(),
        0
    );
    assert_eq!(store.get_step(&run_id, "id").await.unwrap(), None);
}

#[tokio::test]
async fn a_step_s_start_lands_once_with_the_steps_before_it() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let store = SqlStore::connect(&dsn).await.unwrap();
    let run_id = unique("start-step");
    let lease = store.start_run(&record(&run_id)).await.unwrap();
    let steps = [("id".to_owned(), json!({ "id": 2 }))];
    let event = started(&run_id, lease.generation);
    for flush in [true, false] {
        store.start_step(&steps, &event, flush).await.unwrap();
    }
    assert_eq!(
        store.count_step_starts(&run_id, "pay", &[]).await.unwrap(),
        1
    );
    let step = store.get_step(&run_id, "id").await.unwrap();
    assert_eq!(step, Some(json!({ "id": 2 })));
}

fn unique(name: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{name}-{nanos}")
}
