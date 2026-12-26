//! A retention pass over 1,000,000 rows on Postgres (ADR 0029): how long it takes, the longest
//! transaction it holds open, the table locks it takes, and the latency of a writer starting runs
//! meanwhile. Runs only with `BLOK_RETENTION_BENCH_URL` set (a database it may fill and empty):
//!
//! `BLOK_RETENTION_BENCH_URL=postgres://blok@127.0.0.1:55450/blok_s4 cargo test --offline \
//!   -p blok-store-sql --test retention_bench -- --nocapture`
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_lines
)]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use blok_engine::{SqlGateway, SqlStatement};
use blok_store_sql::{RetentionReport, SqlStore};
use serde_json::{Value, json};

const DAY: u64 = 86_400_000;
const NOW: u64 = 100 * DAY;
const CUTOFF: u64 = 70 * DAY;
const OLD: u64 = 10 * DAY;

const DURABLE: u64 = 45_000; // 15 rows each: the run, 3 steps, 5 events, a trace run, 5 spans
const TRACE_ONLY: u64 = 40_000; // 6 rows each: a trace run and 5 spans
const IDEMPOTENCY: u64 = 85_000;
const PLANS: u64 = 1_000; // replaced, unused
const RUNNING: u64 = 2_000; // old and unfinished: all 30,000 of their rows stay

async fn exec(store: &SqlStore, sql: &str) -> Vec<Value> {
    let st = SqlStatement {
        sql: sql.to_owned(),
        params: Vec::new(),
        expect: None,
    };
    let out = store.run(&[st]).await.unwrap();
    out[0].rows.iter().cloned().map(Value::Object).collect()
}

async fn count(store: &SqlStore, table: &str) -> u64 {
    exec(store, &format!("SELECT COUNT(*) AS n FROM {table}")).await[0]["n"]
        .as_u64()
        .unwrap()
}

/// Durable runs `prefix-1..=n` in `status`, each with its steps, events and trace.
async fn seed_runs(store: &SqlStore, prefix: &str, status: &str, n: u64) {
    let ids = format!("SELECT '{prefix}-' || i AS id FROM generate_series(1, {n}) AS i");
    exec(
        store,
        &format!(
            "INSERT INTO blok_runs (run_id, workflow_id, status, input_json, created_at_ms,
                updated_at_ms, plan_hash)
             SELECT id, 'pay@1', '{status}', '{{\"order\":1}}', {OLD}, {OLD}, 'plan-live'
             FROM ({ids}) s"
        ),
    )
    .await;
    for (table, per, cols, vals) in [
        (
            "blok_run_steps",
            3,
            "run_id, step_key, output_json, generation, at_ms",
            format!("id, 'step-' || k, '{{\"ok\":true}}', 1, {OLD}"),
        ),
        (
            "blok_run_events",
            5,
            "run_id, generation, step_key, kind, at_ms",
            format!("id, 1, 'step-' || k, 'succeeded', {OLD}"),
        ),
        (
            "blok_trace_spans",
            5,
            "run_id, seq, span_json, recorded_at_ms",
            format!("id, k, '{{\"name\":\"step\"}}', {OLD}"),
        ),
    ] {
        exec(
            store,
            &format!(
                "INSERT INTO {table} ({cols}) SELECT {vals}
                 FROM ({ids}) s, generate_series(1, {per}) AS k"
            ),
        )
        .await;
    }
    exec(
        store,
        &format!(
            "INSERT INTO blok_trace_runs (run_id, workflow_id, ok, duration_ms, started_at_ms)
             SELECT id, 'pay@1', 1, 12.5, {OLD} FROM ({ids}) s"
        ),
    )
    .await;
}

async fn seed(store: &SqlStore) {
    seed_runs(store, "done", "completed", DURABLE).await;
    seed_runs(store, "open", "running", RUNNING).await;
    let ids = format!("SELECT 'api-' || i AS id FROM generate_series(1, {TRACE_ONLY}) AS i");
    exec(
        store,
        &format!(
            "INSERT INTO blok_trace_runs (run_id, workflow_id, ok, duration_ms, started_at_ms)
             SELECT id, 'quote@1', 1, 3.5, {OLD} FROM ({ids}) s"
        ),
    )
    .await;
    exec(
        store,
        &format!(
            "INSERT INTO blok_trace_spans (run_id, seq, span_json, recorded_at_ms)
             SELECT id, k, '{{\"name\":\"step\"}}', {OLD}
             FROM ({ids}) s, generate_series(1, 5) AS k"
        ),
    )
    .await;
    exec(
        store,
        &format!(
            "INSERT INTO blok_idempotency (workflow, step_id, runtime_kind, idem_key, value_json,
                expires_at_ms)
             SELECT 'pay@1', 'charge', 'nodejs', 'key-' || i, '{{}}', {}
             FROM generate_series(1, {IDEMPOTENCY}) AS i",
            NOW - 1
        ),
    )
    .await;
    exec(
        store,
        &format!(
            "INSERT INTO blok_workflow_plans (plan_hash, workflow_id, ir_json, created_at_ms)
             SELECT 'plan-' || i, 'wf-' || (i % 10) || '@1', '{{}}', {OLD} + i
             FROM generate_series(1, {PLANS}) AS i
             UNION ALL SELECT 'plan-live', 'pay@1', '{{}}', {OLD}
             UNION ALL SELECT 'plan-newest-' || i, 'wf-' || i || '@1', '{{}}', {OLD} + 100000
             FROM generate_series(0, 9) AS i"
        ),
    )
    .await;
    exec(store, "ANALYZE").await;
}

/// Samples, every 10 ms, the table locks retention's transactions hold on `blok_*` tables (a
/// session whose last statement is a `DELETE FROM blok_*`) and the oldest such open transaction.
struct Sampler {
    modes: BTreeSet<String>,
    max_locks: u64,
    longest_tx_ms: f64,
}

async fn sample(admin: Arc<SqlStore>, stop: Arc<AtomicBool>) -> Sampler {
    let mut out = Sampler {
        modes: BTreeSet::new(),
        max_locks: 0,
        longest_tx_ms: 0.0,
    };
    while !stop.load(Ordering::Relaxed) {
        let locks = exec(
            &admin,
            "SELECT l.mode || ' ' || c.relname AS lock FROM pg_locks l
             JOIN pg_class c ON c.oid = l.relation
             JOIN pg_stat_activity a ON a.pid = l.pid
             WHERE l.granted AND l.locktype = 'relation' AND c.relname LIKE 'blok\\_%'
               AND a.query LIKE 'DELETE FROM blok%'",
        )
        .await;
        out.max_locks = out.max_locks.max(locks.len() as u64);
        for lock in &locks {
            out.modes.insert(lock["lock"].as_str().unwrap().to_owned());
        }
        let tx = exec(
            &admin,
            "SELECT CAST(COALESCE(MAX(EXTRACT(EPOCH FROM clock_timestamp() - xact_start)), 0)
                * 1000 AS DOUBLE PRECISION) AS ms
             FROM pg_stat_activity WHERE query LIKE 'DELETE FROM blok%' AND state <> 'idle'",
        )
        .await;
        out.longest_tx_ms = out.longest_tx_ms.max(tx[0]["ms"].as_f64().unwrap());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    out
}

/// Starts runs one after another (a run row and its first step, one transaction each) and keeps
/// each latency in µs.
async fn write(store: Arc<SqlStore>, stop: Arc<AtomicBool>, tag: &'static str) -> Vec<u64> {
    let mut lat = Vec::new();
    let mut i = 0;
    while !stop.load(Ordering::Relaxed) {
        i += 1;
        let id = format!("{tag}-{i}");
        let started = Instant::now();
        let batch = [
            SqlStatement {
                sql: "INSERT INTO blok_runs (run_id, workflow_id, status, input_json,
                        created_at_ms, updated_at_ms) VALUES ($1, 'pay@1', 'running', '{}', $2, $2)"
                    .to_owned(),
                params: vec![json!(id), json!(NOW)],
                expect: None,
            },
            SqlStatement {
                sql: "INSERT INTO blok_run_steps (run_id, step_key, output_json) VALUES ($1, 's', '{}')"
                    .to_owned(),
                params: vec![json!(id)],
                expect: None,
            },
        ];
        store.run(&batch).await.unwrap();
        lat.push(u64::try_from(started.elapsed().as_micros()).unwrap());
    }
    lat.sort_unstable();
    lat
}

fn pct(sorted: &[u64], p: f64) -> f64 {
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx] as f64 / 1000.0
}

async fn writer_for(store: &Arc<SqlStore>, tag: &'static str, secs: u64) -> Vec<u64> {
    let stop = Arc::new(AtomicBool::new(false));
    let task = tokio::spawn(write(Arc::clone(store), Arc::clone(&stop), tag));
    tokio::time::sleep(Duration::from_secs(secs)).await;
    stop.store(true, Ordering::Relaxed);
    task.await.unwrap()
}

#[tokio::test]
async fn postgres_retention_pass_over_a_million_rows() {
    let Ok(dsn) = std::env::var("BLOK_RETENTION_BENCH_URL") else {
        return;
    };
    let schema = "blok_retention_bench";
    let admin = Arc::new(SqlStore::connect(&dsn).await.unwrap());
    exec(&admin, &format!("DROP SCHEMA IF EXISTS {schema} CASCADE")).await;
    exec(&admin, &format!("CREATE SCHEMA {schema}")).await;
    let joiner = if dsn.contains('?') { '&' } else { '?' };
    let url = format!("{dsn}{joiner}options=-c%20search_path%3D{schema}");
    let store = Arc::new(SqlStore::connect(&url).await.unwrap());

    let seeding = Instant::now();
    seed(&store).await;
    let tables = [
        "blok_runs",
        "blok_run_steps",
        "blok_run_events",
        "blok_trace_runs",
        "blok_trace_spans",
        "blok_idempotency",
        "blok_workflow_plans",
    ];
    let mut before = 0;
    for table in tables {
        before += count(&store, table).await;
    }
    eprintln!("seeded {before} rows in {:?}", seeding.elapsed());
    for line in exec(
        &store,
        &format!(
            "EXPLAIN DELETE FROM blok_runs WHERE run_id IN (SELECT run_id FROM blok_runs
             WHERE status IN ('completed', 'failed', 'compensated', 'abandoned', 'cancelled')
               AND updated_at_ms < {CUTOFF} LIMIT 500 FOR UPDATE SKIP LOCKED) RETURNING run_id"
        ),
    )
    .await
    {
        eprintln!("  {}", line["QUERY PLAN"].as_str().unwrap_or_default());
    }

    let idle = writer_for(&store, "idle", 3).await;

    let stop = Arc::new(AtomicBool::new(false));
    let sampling = tokio::spawn(sample(Arc::clone(&admin), Arc::clone(&stop)));
    let writer = tokio::spawn(write(Arc::clone(&store), Arc::clone(&stop), "busy"));
    let started = Instant::now();
    let mut total = RetentionReport::default();
    let mut steps = 0;
    let mut longest_step = Duration::ZERO;
    loop {
        let step_started = Instant::now();
        let batch = store.retention_step(CUTOFF, NOW).await.unwrap();
        longest_step = longest_step.max(step_started.elapsed());
        steps += 1;
        total.runs += batch.runs;
        total.traces += batch.traces;
        total.plans += batch.plans;
        total.idempotency += batch.idempotency;
        if [batch.runs, batch.traces, batch.plans, batch.idempotency]
            .iter()
            .all(|n| *n < blok_store_sql::RETENTION_BATCH)
        {
            break;
        }
    }
    let pass = started.elapsed();
    stop.store(true, Ordering::Relaxed);
    let sampled = sampling.await.unwrap();
    let busy = writer.await.unwrap();

    let mut after = 0;
    for table in tables {
        after += count(&store, table).await;
    }
    // The writer added a run and a step per run it started.
    let written = 2 * (idle.len() + busy.len()) as u64;
    let deleted = before + written - after;
    eprintln!("deleted {deleted} rows ({total:?}) in {steps} steps, {pass:?}");
    eprintln!(
        "  {:.0} rows/s, longest step {longest_step:?}, longest open DELETE transaction seen {:.1} ms",
        deleted as f64 / pass.as_secs_f64(),
        sampled.longest_tx_ms
    );
    eprintln!(
        "  table locks retention held (max {} at once): {:?}",
        sampled.max_locks, sampled.modes
    );
    eprintln!(
        "  writer idle: {} runs, p50 {:.2} ms, p99 {:.2} ms, max {:.2} ms",
        idle.len(),
        pct(&idle, 0.5),
        pct(&idle, 0.99),
        pct(&idle, 1.0)
    );
    eprintln!(
        "  writer during the pass: {} runs, p50 {:.2} ms, p99 {:.2} ms, max {:.2} ms",
        busy.len(),
        pct(&busy, 0.5),
        pct(&busy, 0.99),
        pct(&busy, 1.0)
    );

    assert_eq!(total.runs, DURABLE);
    assert_eq!(total.traces, TRACE_ONLY);
    assert_eq!(total.plans, PLANS);
    assert_eq!(total.idempotency, IDEMPOTENCY);
    assert!(deleted >= 1_000_000, "{deleted}");
    assert_eq!(
        count(&store, "blok_run_events").await,
        RUNNING * 5,
        "unfinished runs keep their rows"
    );
    assert!(
        sampled
            .modes
            .iter()
            // FOR UPDATE takes RowShareLock; none of the three blocks an INSERT or an UPDATE.
            .all(|m| ["RowExclusiveLock", "RowShareLock", "AccessShareLock"]
                .iter()
                .any(|ok| m.starts_with(ok))),
        "{:?}",
        sampled.modes
    );
    exec(&admin, &format!("DROP SCHEMA {schema} CASCADE")).await;
}
