//! Resilience 4: a soak. Two `blokctl serve --workers` replicas on one Postgres take a mixed
//! load (payments, effect-free pings, durable timers, checkouts with signals, queue jobs) for
//! `BLOK_SOAK_MINUTES` (120). Every minute it samples the replicas' memory (with their workers),
//! the Postgres connections, the latency and the errors, into `$BLOK_RESILIENCE_OUT/soak-*.csv`.
//! All of them must stay flat, and at the end nothing is lost or doubled.
//! Run with `scripts/resilience/run.sh soak` (`BLOK_SOAK_MINUTES=5` for a short one).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod resilience_common;

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use resilience_common::{Db, Pg, Replica, as_i64, client, now_ms, percentile, send, token};
use serde_json::{Value, json};

/// What one minute of load saw.
#[derive(Default)]
struct Minute {
    latencies: Vec<f64>,
    errors: Vec<String>,
}

type Sink = Arc<Mutex<Minute>>;

/// One sample row of the CSV.
#[derive(Debug, Clone)]
struct Sample {
    minute: u64,
    rss_mb: Vec<f64>,
    pg_conns: i64,
    requests: usize,
    p50: f64,
    p99: f64,
    max: f64,
    errors: usize,
    stuck_runs: i64,
    pg_mb: f64,
}

#[tokio::test]
#[ignore = "two hours (BLOK_SOAK_MINUTES): scripts/resilience/run.sh soak"]
async fn two_replicas_under_mixed_load_stay_flat() {
    let minutes: u64 = std::env::var("BLOK_SOAK_MINUTES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(120);
    let pg = Pg::init("soak");
    let db = Db::connect(&pg.url).await;
    db.create_charges().await;
    let dir = resilience_common::project("soak", &["@blok/queue"]).await;
    let mut a = Replica::start(&dir, &pg.url, 3178).await;
    let mut b = Replica::start(&dir, &pg.url, 3179).await;
    let prefix = format!("soak-{}", now_ms());
    let bases = vec![a.base.clone(), b.base.clone()];
    let sink: Sink = Arc::default();
    let stop = Arc::new(AtomicBool::new(false));
    let workers = spawn_mix(&bases, &prefix, &sink, &stop);

    let csv = csv_path();
    let mut samples = Vec::new();
    for minute in 1..=minutes {
        tokio::time::sleep(Duration::from_secs(60)).await;
        let sample = sample(minute, &db, &pg, [&a, &b], &sink).await;
        log_sample(&csv, &sample);
        samples.push(sample);
        assert!(disk_free_gb() >= 3, "under 3 GB free on /: soak stopped");
    }
    stop.store(true, Ordering::Relaxed);
    for worker in workers {
        worker.await.unwrap();
    }
    assert!(
        a.alive() && b.alive(),
        "a replica died:\n{}\n{}",
        a.log(),
        b.log()
    );
    audit_all(&db, &prefix).await;
    leftovers(&db).await;
    flat(&samples);
}

/// What is left in the journal once the load stopped and every run settled: no run may still be
/// running or waiting, no job pending or claimed, and no signal untaken.
async fn leftovers(db: &Db) {
    let group = |table: &str| {
        format!("SELECT status, COUNT(*) AS n FROM {table} GROUP BY status ORDER BY status")
    };
    let pairs = |rows: Vec<serde_json::Map<String, Value>>| -> Vec<(String, i64)> {
        rows.iter()
            .map(|r| {
                (
                    r["status"].as_str().unwrap_or("?").to_owned(),
                    as_i64(&r["n"]),
                )
            })
            .collect()
    };
    let runs = pairs(db.rows(&group("blok_runs"), vec![]).await);
    let jobs = pairs(db.rows(&group("blok_dispatch"), vec![]).await);
    let untaken = "SELECT COUNT(*) AS n FROM blok_run_signals WHERE taken_by IS NULL";
    let untaken = db.count(untaken, vec![]).await;
    println!("RESULT soak/leftover: runs={runs:?} jobs={jobs:?} untaken_signals={untaken}");
    let open = |set: &[(String, i64)], names: &[&str]| -> i64 {
        set.iter()
            .filter(|(s, _)| names.contains(&s.as_str()))
            .map(|(_, n)| n)
            .sum()
    };
    assert_eq!(
        open(&runs, &["running", "waiting", "unwinding", "queued"]),
        0,
        "runs left open: {runs:?}"
    );
    assert_eq!(
        open(&jobs, &["pending", "claimed"]),
        0,
        "jobs left open: {jobs:?}"
    );
    assert_eq!(untaken, 0, "signals never taken");
}

/// The mixed load: each task loops one kind of call with a pause, about 20 calls a second in all.
fn spawn_mix(
    bases: &[String],
    prefix: &str,
    sink: &Sink,
    stop: &Arc<AtomicBool>,
) -> Vec<tokio::task::JoinHandle<()>> {
    let kinds = [
        ("pay", 4, 400),
        ("ping", 2, 200),
        ("timer", 1, 1000),
        ("checkout", 1, 1000),
        ("queue", 1, 500),
    ];
    let mut tasks = Vec::new();
    for (kind, workers, pause_ms) in kinds {
        for w in 0..workers {
            let (bases, sink, stop) = (bases.to_vec(), sink.clone(), stop.clone());
            let prefix = format!("{prefix}-{kind}-w{w}");
            tasks.push(tokio::spawn(async move {
                let client = client();
                let mut i = 0usize;
                while !stop.load(Ordering::Relaxed) {
                    let order = format!("{prefix}-{i}");
                    let (base, other) = (&bases[i % 2], &bases[(i + 1) % 2]);
                    call(&client, kind, (base, other), &order, &sink).await;
                    i += 1;
                    tokio::time::sleep(Duration::from_millis(pause_ms)).await;
                }
            }));
        }
    }
    tasks
}

/// One call of `kind`; a checkout is answered 202 and then signalled on the other replica.
async fn call(
    client: &reqwest::Client,
    kind: &str,
    (base, other): (&str, &str),
    order: &str,
    sink: &Sink,
) {
    let post = reqwest::Method::POST;
    let (method, path, body, want) = match kind {
        "pay" => (
            post,
            "/pay",
            json!({ "order": order, "ms": 50, "hold": 0 }),
            200,
        ),
        "ping" => (reqwest::Method::GET, "/ping", Value::Null, 200),
        "timer" => (post, "/timer", json!({ "order": order }), 202),
        "checkout" => (post, "/checkout", json!({ "order": order }), 202),
        _ => (
            post,
            "/queues/payments/jobs",
            json!({ "order": order, "ms": 10, "hold": 0 }),
            202,
        ),
    };
    // The enqueue route takes an admin token and one Idempotency-Key per job.
    let (bearer, key) = (format!("Bearer {}", token()), format!("job-{order}"));
    let job = [
        ("authorization", bearer.as_str()),
        ("idempotency-key", key.as_str()),
    ];
    let headers: &[(&str, &str)] = if path.starts_with("/queues/") {
        &job
    } else {
        &[]
    };
    let answer = send(client, method, &format!("{base}{path}"), headers, &body).await;
    record(sink, kind, answer.status, want, answer.ms, &answer.body);
    if kind != "checkout" || answer.status != 202 {
        return;
    }
    let run = answer.body["runId"].as_str().unwrap_or("?");
    let url = format!("{other}/__blok/api/runs/{run}/signals/paid");
    let bearer = format!("Bearer {}", token());
    let key = format!("psp-evt-{order}");
    let headers = [
        ("authorization", bearer.as_str()),
        ("idempotency-key", key.as_str()),
    ];
    let paid = json!({ "ref": format!("{order}-paid") });
    let answer = send(client, reqwest::Method::POST, &url, &headers, &paid).await;
    record(sink, "signal", answer.status, 202, answer.ms, &answer.body);
}

fn record(sink: &Sink, kind: &str, status: u16, want: u16, ms: f64, body: &Value) {
    let mut minute = sink.lock().unwrap();
    minute.latencies.push(ms);
    if status != want {
        minute.errors.push(format!("{kind} {status} {body}"));
    }
}

async fn sample(minute: u64, db: &Db, pg: &Pg, replicas: [&Replica; 2], sink: &Sink) -> Sample {
    let seen = std::mem::take(&mut *sink.lock().unwrap());
    for error in seen.errors.iter().take(3) {
        eprintln!("minute {minute} error: {error}");
    }
    let conns = "SELECT COUNT(*) AS n FROM pg_stat_activity WHERE backend_type = 'client backend'";
    let stuck = "SELECT COUNT(*) AS n FROM blok_runs WHERE status IN ('running', 'waiting') \
                 AND updated_at_ms < $1";
    let old = i64::try_from(now_ms()).unwrap() - 120_000;
    #[allow(clippy::cast_precision_loss)]
    let to_mb = |bytes: u64| bytes as f64 / 1_048_576.0;
    Sample {
        minute,
        rss_mb: replicas.iter().map(|r| to_mb(r.rss_kb() * 1024)).collect(),
        pg_conns: db.count(conns, vec![]).await,
        requests: seen.latencies.len(),
        p50: percentile(&seen.latencies, 50.0),
        p99: percentile(&seen.latencies, 99.0),
        max: percentile(&seen.latencies, 100.0),
        errors: seen.errors.len(),
        stuck_runs: db.count(stuck, vec![json!(old)]).await,
        pg_mb: to_mb(pg.disk_bytes()),
    }
}

fn csv_path() -> std::path::PathBuf {
    let dir = std::env::var_os("BLOK_RESILIENCE_OUT").map_or_else(std::env::temp_dir, Into::into);
    let path = dir.join(format!("soak-{}.csv", now_ms()));
    std::fs::write(
        &path,
        "minute,rss_a_mb,rss_b_mb,pg_conns,requests,p50_ms,p99_ms,max_ms,errors,stuck_runs,pg_mb\n",
    )
    .unwrap();
    println!("soak samples: {}", path.display());
    path
}

fn log_sample(csv: &std::path::Path, s: &Sample) {
    let line = format!(
        "{},{:.1},{:.1},{},{},{:.1},{:.1},{:.1},{},{},{:.1}",
        s.minute,
        s.rss_mb[0],
        s.rss_mb[1],
        s.pg_conns,
        s.requests,
        s.p50,
        s.p99,
        s.max,
        s.errors,
        s.stuck_runs,
        s.pg_mb
    );
    println!("SAMPLE {line}");
    let mut file = std::fs::OpenOptions::new().append(true).open(csv).unwrap();
    writeln!(file, "{line}").unwrap();
}

fn disk_free_gb() -> u64 {
    let out = std::process::Command::new("df")
        .args(["-g", "/"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .nth(1)
        .and_then(|l| l.split_whitespace().nth(3)?.parse().ok())
        .unwrap_or(0)
}

/// Every kind of run of the soak finished, with each charge once.
async fn audit_all(db: &Db, prefix: &str) {
    for (workflow, kind) in [
        ("pay", "pay"),
        ("timer", "timer"),
        ("checkout", "checkout"),
        ("deliver", "queue"),
    ] {
        let audit = resilience_common::settle(db, workflow, &format!("{prefix}-{kind}"), 180).await;
        println!(
            "RESULT soak/{kind}: runs={} statuses={:?} doubled={} doubled_runs={} lost_effects={} errors={:?}",
            audit.runs.len(),
            audit.status_counts(),
            audit.doubled().len(),
            audit.doubled_runs().len(),
            audit.lost_effects().len(),
            audit.errors.iter().take(5).collect::<Vec<_>>(),
        );
        assert_eq!(
            audit.unfinished(),
            0,
            "{kind}: runs not completed: {:?}",
            audit.errors
        );
        assert!(
            audit.doubled().is_empty(),
            "{kind}: doubled: {:?}",
            audit.doubled()
        );
        assert!(
            audit.doubled_runs().is_empty(),
            "{kind}: two runs: {:?}",
            audit.doubled_runs()
        );
        assert!(
            audit.lost_effects().is_empty(),
            "{kind}: lost: {:?}",
            audit.lost_effects()
        );
    }
    let paid = "SELECT COUNT(*) AS n FROM res_charges WHERE order_id LIKE $1";
    println!(
        "RESULT soak: charges={}",
        as_i64(&json!(
            db.count(paid, vec![json!(format!("{prefix}%"))]).await
        ))
    );
}

/// Flat: the last fifth of the soak against the first fifth after a two-minute warm-up.
fn flat(samples: &[Sample]) {
    let warm: Vec<&Sample> = samples.iter().filter(|s| s.minute > 2).collect();
    let fifth = (warm.len() / 5).max(1);
    let (head, tail) = (
        &warm[..fifth.min(warm.len())],
        &warm[warm.len().saturating_sub(fifth)..],
    );
    #[allow(clippy::cast_precision_loss)]
    let mean = |set: &[&Sample], f: &dyn Fn(&Sample) -> f64| {
        set.iter().map(|s| f(s)).sum::<f64>() / set.len().max(1) as f64
    };
    let rss = |s: &Sample| s.rss_mb.iter().sum::<f64>();
    #[allow(clippy::cast_precision_loss)]
    let conns = |s: &Sample| s.pg_conns as f64;
    let p99 = |s: &Sample| s.p99;
    let errors: usize = samples.iter().map(|s| s.errors).sum();
    let (rss0, rss1) = (mean(head, &rss), mean(tail, &rss));
    let (c0, c1) = (mean(head, &conns), mean(tail, &conns));
    let (l0, l1) = (mean(head, &p99), mean(tail, &p99));
    let stuck = samples.iter().map(|s| s.stuck_runs).max().unwrap_or(0);
    println!(
        "RESULT soak/flat: minutes={} rss_mb {rss0:.0} -> {rss1:.0} pg_conns {c0:.1} -> {c1:.1} \
         p99_ms {l0:.0} -> {l1:.0} errors={errors} max_stuck_runs={stuck}",
        samples.len()
    );
    assert_eq!(errors, 0, "calls failed during the soak");
    assert!(
        rss1 <= rss0 * 1.25 + 16.0,
        "memory grew: {rss0:.0} -> {rss1:.0} MB"
    );
    assert!(
        c1 <= c0 + 2.0,
        "Postgres connections grew: {c0:.1} -> {c1:.1}"
    );
    assert!(
        l1 <= l0 * 2.0 + 20.0,
        "p99 latency grew: {l0:.0} -> {l1:.0} ms"
    );
    assert_eq!(stuck, 0, "runs stuck for over two minutes");
}
