//! Resilience 3: durable `wait` wake-ups and signals contested by three replicas. Timer runs
//! all wake at about the same moment, and one replica is killed with SIGKILL as they come due;
//! checkout runs each get their provider's `paid` signal twice at once (a retried webhook, same
//! `Idempotency-Key`) on two different replicas. Every wake-up and every signal must be taken
//! exactly once, and none lost. Run with `scripts/resilience/run.sh signals`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod resilience_common;

use std::time::Duration;

use resilience_common::{Audit, Db, Pg, Replica, as_i64, client, now_ms, post, send, token};
use serde_json::{Value, json};

const PORTS: [u16; 3] = [3175, 3176, 3177];

fn runs_wanted() -> usize {
    std::env::var("BLOK_RES_RUNS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(150)
}

#[tokio::test]
#[ignore = "about 2 minutes: scripts/resilience/run.sh signals"]
async fn waits_and_signals_contested_by_three_replicas_are_taken_once() {
    let pg = Pg::init("signals");
    let db = Db::connect(&pg.url).await;
    db.create_charges().await;
    let dir = resilience_common::project("signals", &[]).await;
    let mut replicas = Vec::new();
    for port in PORTS {
        replicas.push(Replica::start(&dir, &pg.url, port).await);
    }
    timers(&db, &dir, &pg.url, &mut replicas).await;
    signals(&db, &replicas).await;
}

/// Starts `n` runs of `path` at once over the replicas; their run ids (each answer is 202).
async fn start_runs(bases: &[String], path: &str, prefix: &str, n: usize) -> Vec<(String, String)> {
    let calls = (0..n).map(|i| {
        let url = format!("{}{path}", bases[i % bases.len()]);
        let order = format!("{prefix}-{i}");
        async move {
            let answer = post(&client(), &url, &json!({ "order": order })).await;
            assert_eq!(answer.status, 202, "{order}: {:?}", answer.body);
            (order, answer.body["runId"].as_str().unwrap().to_owned())
        }
    });
    futures_join(calls).await
}

async fn futures_join<F>(calls: impl Iterator<Item = F>) -> Vec<F::Output>
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    let tasks: Vec<_> = calls.map(tokio::spawn).collect();
    let mut out = Vec::new();
    for task in tasks {
        out.push(task.await.unwrap());
    }
    out
}

/// Timer runs wake 3 s after they start; one replica is killed just as they come due.
async fn timers(db: &Db, dir: &std::path::Path, dsn: &str, replicas: &mut [Replica]) {
    let prefix = format!("timer-{}", now_ms());
    let n = runs_wanted();
    let bases: Vec<String> = replicas.iter().map(|r| r.base.clone()).collect();
    let runs = start_runs(&bases, "/timer", &prefix, n).await;
    tokio::time::sleep(Duration::from_millis(3200)).await;
    replicas[0].kill9();
    replicas[0] = Replica::start(dir, dsn, PORTS[0]).await;
    let audit = resilience_common::settle(db, "timer", &prefix, 120).await;
    println!(
        "RESULT signals/timers: runs={} statuses={:?} generations={:?} \
         doubled={:?} lost_effects={:?} errors={:?}",
        runs.len(),
        audit.status_counts(),
        audit.generations(),
        audit.doubled(),
        audit.lost_effects(),
        audit.errors.iter().take(5).collect::<Vec<_>>(),
    );
    check(&audit, n);
}

fn check(audit: &Audit, n: usize) {
    assert_eq!(audit.runs.len(), n, "runs missing");
    assert!(
        audit.doubled_runs().is_empty(),
        "{:?}",
        audit.doubled_runs()
    );
    assert_eq!(
        audit.unfinished(),
        0,
        "runs not completed: {:?}",
        audit.errors
    );
    assert!(
        audit.doubled().is_empty(),
        "wake-ups taken twice: {:?}",
        audit.doubled()
    );
    assert!(
        audit.lost_effects().is_empty(),
        "lost: {:?}",
        audit.lost_effects()
    );
}

/// Checkout runs wait for `paid`; each gets it twice at once, on two replicas, same key.
async fn signals(db: &Db, replicas: &[Replica]) {
    let prefix = format!("checkout-{}", now_ms());
    let n = runs_wanted();
    let bases: Vec<String> = replicas.iter().map(|r| r.base.clone()).collect();
    let runs = start_runs(&bases, "/checkout", &prefix, n).await;
    let bearer = format!("Bearer {}", token());
    let sends = runs.iter().enumerate().flat_map(|(i, (order, run))| {
        (0..2).map({
            let (bases, bearer) = (bases.clone(), bearer.clone());
            move |copy| {
                let url = format!(
                    "{}/__blok/api/runs/{run}/signals/paid",
                    bases[(i + copy) % 3]
                );
                let (key, bearer) = (format!("psp-evt-{order}"), bearer.clone());
                let body = json!({ "ref": format!("{order}-paid") });
                async move {
                    let headers = [
                        ("authorization", bearer.as_str()),
                        ("idempotency-key", key.as_str()),
                    ];
                    send(&client(), reqwest::Method::POST, &url, &headers, &body)
                        .await
                        .status
                }
            }
        })
    });
    let statuses = futures_join(sends).await;
    let audit = resilience_common::settle(db, "checkout", &prefix, 120).await;
    let taken = taken_per_run(db, &prefix).await;
    println!(
        "RESULT signals/checkout: runs={} signal_answers={:?} statuses={:?} generations={:?} \
         signal_rows_per_run={:?} taken_per_run={:?} doubled={:?} errors={:?}",
        runs.len(),
        count(&statuses),
        audit.status_counts(),
        audit.generations(),
        taken.0,
        taken.1,
        audit.doubled(),
        audit.errors.iter().take(5).collect::<Vec<_>>(),
    );
    assert!(statuses.iter().all(|s| *s == 202), "a signal was refused");
    check(&audit, n);
    assert_eq!(
        taken.0,
        vec![(1, n)],
        "each run must hold one signal row, taken once"
    );
    assert_eq!(
        taken.1,
        vec![(1, n)],
        "each run must consume its signal once"
    );
    paid_refs(db, &prefix, n).await;
}

fn count<T: Ord + Copy>(items: &[T]) -> Vec<(T, usize)> {
    let mut map = std::collections::BTreeMap::new();
    for item in items {
        *map.entry(*item).or_insert(0) += 1;
    }
    map.into_iter().collect()
}

/// `(signal rows per run, rows taken per run)`, each as `[(per run, runs)]`. ADR 0022 lists a
/// `signal_consumed` event, but no such event is written: `taken_by` is the only record.
async fn taken_per_run(db: &Db, prefix: &str) -> (Vec<(i64, usize)>, Vec<(i64, usize)>) {
    let rows = db
        .rows(
            "SELECT r.run_id, COUNT(s.run_id) AS n, COUNT(s.taken_by) AS taken FROM blok_runs r \
             LEFT JOIN blok_run_signals s ON s.run_id = r.run_id \
             WHERE r.input_json LIKE $1 AND r.workflow_id LIKE '%/checkout@%' GROUP BY r.run_id",
            vec![json!(format!("%{prefix}%"))],
        )
        .await;
    let per = |field: &str| count(&rows.iter().map(|r| as_i64(&r[field])).collect::<Vec<_>>());
    (per("n"), per("taken"))
}

/// Every completed checkout returns the payload of its own signal.
async fn paid_refs(db: &Db, prefix: &str, n: usize) {
    let rows = db
        .rows(
            "SELECT output_json FROM blok_runs WHERE input_json LIKE $1 \
             AND workflow_id LIKE '%/checkout@%'",
            vec![json!(format!("%{prefix}%"))],
        )
        .await;
    let right = rows
        .iter()
        .filter_map(|r| r["output_json"].as_str())
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .filter(|out| {
            let order = out["order"].as_str().unwrap_or("?");
            out["paid"]["ref"].as_str() == Some(&format!("{order}-paid"))
        })
        .count();
    assert_eq!(right, n, "runs that did not get their own payload");
}
