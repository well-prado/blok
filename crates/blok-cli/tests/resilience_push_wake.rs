//! CLOUD-36 (P0-13): push wake-ups. Two `blokctl serve --workers` replicas share one Postgres;
//! runs wait for a `paid` signal, and each signal goes to the replica that did not start the run.
//! The time from the signal's answer to the run's completion is measured with wake-ups off
//! (`BLOK_PUSH_WAKE=0`: the workers only poll, every second) and on (the signal wakes this
//! replica's claimer, and the host's trigger `NOTIFY blok_wake` wakes the other one; polling every
//! 10 s there, so a lost wake-up costs seconds and a slow machine does not). The numbers go to
//! docs/benchmarks/engine-durable.md. Needs `initdb`/`pg_ctl` on PATH.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod resilience_common;

use std::time::{Duration, Instant};

use resilience_common::{Db, Pg, Replica, client, now_ms, percentile, post, send, token};
use serde_json::json;

const PORTS: [u16; 2] = [3195, 3196];

fn runs_wanted() -> usize {
    std::env::var("BLOK_RES_RUNS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(40)
}

/// Signal-to-completion times in ms, one run at a time, with `BLOK_PUSH_WAKE` set to `wake`
/// and the workers polling every `poll_ms`.
async fn measure(pg: &Pg, db: &Db, wake: &str, poll_ms: &str) -> Vec<f64> {
    let dir = resilience_common::project(&format!("wake-{wake}"), &[]).await;
    let env = [("BLOK_PUSH_WAKE", wake)];
    let args = ["--poll-ms", poll_ms];
    let a = Replica::start_args(&dir, &pg.url, PORTS[0], &env, &args).await;
    let b = Replica::start_args(&dir, &pg.url, PORTS[1], &env, &args).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let prefix = format!("wake{wake}-{}", now_ms());
    let bearer = format!("Bearer {}", token());
    let mut took = Vec::new();
    for i in 0..runs_wanted() {
        let (start, other) = if i % 2 == 0 { (&a, &b) } else { (&b, &a) };
        let order = format!("{prefix}-{i}");
        let started = post(
            &client(),
            &format!("{}/checkout", start.base),
            &json!({ "order": order }),
        )
        .await;
        assert_eq!(started.status, 202, "{order}: {:?}", started.body);
        let run = started.body["runId"].as_str().unwrap().to_owned();
        let waiting =
            "SELECT COUNT(*) AS n FROM blok_runs WHERE run_id = $1 AND status = 'waiting'";
        db.wait_for(waiting, &[json!(run)], 1, 30).await;
        let url = format!("{}/__blok/api/runs/{run}/signals/paid", other.base);
        let headers = [("authorization", bearer.as_str())];
        let sent = send(
            &client(),
            reqwest::Method::POST,
            &url,
            &headers,
            &json!({ "ref": order }),
        )
        .await;
        assert_eq!(sent.status, 202, "signal: {:?}", sent.body);
        let at = Instant::now();
        let done = "SELECT COUNT(*) AS n FROM blok_runs WHERE run_id = $1 AND status = 'completed'";
        loop {
            if db.count(done, vec![json!(run)]).await == 1 {
                break;
            }
            assert!(
                at.elapsed() < Duration::from_secs(30),
                "run {run} never finished"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        took.push(at.elapsed().as_secs_f64() * 1000.0);
    }
    drop((a, b));
    took
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs initdb/pg_ctl; run with --ignored (CI resilience step)"]
async fn a_signal_resumes_its_run_without_waiting_for_the_poll() {
    let pg = Pg::init("pushwake");
    let db = Db::connect(&pg.url).await;
    db.create_charges().await;
    let off = measure(&pg, &db, "0", "1000").await;
    let on = measure(&pg, &db, "1", "10000").await;
    let line = |label: &str, v: &[f64]| {
        format!(
            "{label}: runs={} p50={:.1}ms p99={:.1}ms max={:.1}ms",
            v.len(),
            percentile(v, 50.0),
            percentile(v, 99.0),
            percentile(v, 100.0)
        )
    };
    println!("RESULT push-wake {}", line("poll only", &off));
    println!("RESULT push-wake {}", line("push", &on));
    // Polling every second leaves a signalled run waiting half a second on average; a push wakes
    // it within the time a claim takes.
    assert!(percentile(&on, 50.0) < 150.0, "{}", line("push", &on));
    // The slowest run too: a lost wake-up waits for the 10 s poll, a busy CI runner stalls for less
    // (440 ms seen, BLOK-239).
    assert!(percentile(&on, 100.0) < 2000.0, "{}", line("push", &on));
}
