//! BLOK-47: durable `wait` wake-ups raced for by several replicas. Every replica runs a claimer
//! (`serve --workers`), and they all poll the one `blok_runs` table: each due wake-up must be
//! taken by exactly one replica, and none lost, also when a replica dies holding its runs.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use blok_engine::{Fence, RunJournal, RunLease, RunRecord, RunStatus};
use blok_store_sql::SqlStore;
use serde_json::json;
use tokio::task::JoinSet;

const RUNS: usize = 400;
const REPLICAS: usize = 4;
const CLAIMERS_PER_REPLICA: usize = 4;
const LEASE_MS: u64 = 60_000;
/// Times of the test's own clock: far below real time, so no run of another test is due.
const DUE_AT: u64 = 5_000;
const FIRST_POLL: u64 = 10_000;
const AFTER_LEASE: u64 = FIRST_POLL + LEASE_MS + 1;

/// `RUNS` runs that each reached a `wait` whose time has come.
async fn waiting_runs(store: &SqlStore, prefix: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for i in 0..RUNS {
        let run_id = format!("{prefix}-{i:04}");
        let record = RunRecord {
            run_id: run_id.clone(),
            workflow_id: "workflows/wakeups@1".to_owned(),
            plan_hash: None,
            status: RunStatus::Running,
            input: json!({ "i": i }),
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
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
            lease: RunLease {
                owner: Some("caller".to_owned()),
                generation: 1,
                attempt: 1,
                lease_until_ms: Some(1_000 + LEASE_MS),
                next_at_ms: Some(2_000),
            },
            facts: blok_engine::RunFacts::default(),
        };
        store.start_run(&record).await.unwrap();
        let fence = Fence {
            run_id: run_id.clone(),
            generation: 1,
        };
        store
            .schedule_wakeup(&fence, "cooldown", Some(DUE_AT), 1_500, &[])
            .await
            .unwrap();
        ids.push(run_id);
    }
    ids
}

/// Every claimer of every replica polls at `now_ms` until a poll finds nothing; what each
/// claimer took, as `(replica, run, generation)`.
async fn race(replicas: &[Arc<SqlStore>], now_ms: u64, prefix: &str) -> Vec<(usize, String, u64)> {
    let mut tasks = JoinSet::new();
    for (r, store) in replicas.iter().enumerate() {
        for c in 0..CLAIMERS_PER_REPLICA {
            let (store, prefix) = (Arc::clone(store), prefix.to_owned());
            tasks.spawn(async move {
                let worker = format!("replica-{r}-claimer-{c}");
                let mut got = Vec::new();
                loop {
                    let claimed = store
                        .claim_runs(&worker, now_ms, LEASE_MS, 5)
                        .await
                        .unwrap();
                    if claimed.is_empty() {
                        return got;
                    }
                    got.extend(
                        claimed
                            .into_iter()
                            .filter(|run| run.run_id.starts_with(&prefix))
                            .map(|run| (r, run.run_id, run.lease.generation)),
                    );
                }
            });
        }
    }
    tasks.join_all().await.concat()
}

/// How many times each run was taken.
fn takes(claims: &[(usize, String, u64)]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for (_, run, _) in claims {
        *counts.entry(run.clone()).or_insert(0) += 1;
    }
    counts
}

async fn each_wakeup_is_taken_once(replicas: Vec<Arc<SqlStore>>) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let prefix = format!("wake-{nanos}");
    let ids = waiting_runs(&replicas[0], &prefix).await;

    let started = Instant::now();
    let first = race(&replicas, FIRST_POLL, &prefix).await;
    let elapsed = started.elapsed();
    let counts = takes(&first);
    let twice: Vec<_> = counts.iter().filter(|(_, n)| **n > 1).collect();
    assert!(twice.is_empty(), "wake-ups taken twice: {twice:?}");
    assert_eq!(
        counts.keys().cloned().collect::<Vec<_>>(),
        ids,
        "wake-ups lost"
    );
    assert!(first.iter().all(|(_, _, g)| *g == 2), "{first:?}");
    let per_replica = (0..replicas.len())
        .map(|r| first.iter().filter(|(x, _, _)| *x == r).count())
        .collect::<Vec<_>>();
    println!(
        "RESULT wakeup-claims: runs={RUNS} replicas={} claimers={} first_wave={:.0} ms ({:.0} wake-ups/s) per_replica={per_replica:?}",
        replicas.len(),
        replicas.len() * CLAIMERS_PER_REPLICA,
        elapsed.as_secs_f64() * 1000.0,
        f64::from(u32::try_from(RUNS).unwrap()) / elapsed.as_secs_f64(),
    );

    replica_zero_dies(&replicas, &first, &prefix).await;
}

/// Replica 0 dies holding its runs; the others finish theirs. Once the lease runs out, each run
/// replica 0 held is taken again, by one survivor, and no finished run is.
async fn replica_zero_dies(
    replicas: &[Arc<SqlStore>],
    first: &[(usize, String, u64)],
    prefix: &str,
) {
    let mut orphaned = Vec::new();
    for (r, run, generation) in first {
        if *r == 0 {
            orphaned.push(run.clone());
            continue;
        }
        let fence = Fence {
            run_id: run.clone(),
            generation: *generation,
        };
        replicas[*r]
            .complete_run(&fence, RunStatus::Completed, Some(&json!({})), None, 11_000)
            .await
            .unwrap();
    }
    orphaned.sort();
    let second = race(&replicas[1..], AFTER_LEASE, prefix).await;
    let counts = takes(&second);
    assert!(counts.values().all(|n| *n == 1), "taken twice: {counts:?}");
    assert_eq!(
        counts.keys().cloned().collect::<Vec<_>>(),
        orphaned,
        "the dead replica's runs were lost, or a finished run was taken"
    );
    assert!(second.iter().all(|(_, _, g)| *g == 3), "{second:?}");
    println!(
        "RESULT wakeup-claims: orphaned={} retaken_once={}",
        orphaned.len(),
        counts.len()
    );

    // Leave no open run behind for the next test that shares the database.
    for (r, run, generation) in &second {
        let r = r + 1;
        let fence = Fence {
            run_id: run.clone(),
            generation: *generation,
        };
        replicas[r]
            .complete_run(&fence, RunStatus::Completed, Some(&json!({})), None, 80_000)
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_hands_each_wakeup_to_one_claimer() {
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    each_wakeup_is_taken_once(vec![Arc::clone(&store), store]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn postgres_hands_each_wakeup_to_one_replica_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let mut replicas = Vec::new();
    for _ in 0..REPLICAS {
        replicas.push(Arc::new(SqlStore::connect(&dsn).await.unwrap()));
    }
    each_wakeup_is_taken_once(replicas).await;
}
