//! Retention (ADR 0029): a pass deletes finished runs older than the cutoff with every row of
//! theirs, old traces of runs with no journal, unused superseded plans and expired idempotency
//! rows, and keeps everything else: above all, every run that is not finished.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use blok_engine::{SqlGateway, SqlStatement};
use blok_store_sql::{RETENTION_BATCH, RetentionReport, SqlStore};
use serde_json::{Value, json};

const DAY: u64 = 86_400_000;
const NOW: u64 = 100 * DAY;
const CUTOFF: u64 = 70 * DAY;
const OLD: u64 = 10 * DAY;
const RECENT: u64 = 95 * DAY;

async fn exec(store: &SqlStore, sql: &str, params: &[Value]) -> Value {
    let st = SqlStatement {
        sql: sql.to_owned(),
        params: params.to_vec(),
        expect: None,
    };
    let out = store.run(&[st]).await.unwrap();
    Value::Array(out[0].rows.iter().cloned().map(Value::Object).collect())
}

/// A run with one row in every table keyed by its id.
async fn run(store: &SqlStore, id: &str, status: &str, at: u64, plan: Option<&str>) {
    let p = |v: &[Value]| v.to_vec();
    exec(
        store,
        "INSERT INTO blok_runs (run_id, workflow_id, status, input_json, created_at_ms,
            updated_at_ms, plan_hash) VALUES ($1, 'wf@1', $2, '{}', $3, $3, CAST($4 AS TEXT))",
        &p(&[json!(id), json!(status), json!(at), json!(plan)]),
    )
    .await;
    for sql in [
        "INSERT INTO blok_run_steps (run_id, step_key, output_json, generation, at_ms)
         VALUES ($1, 's', '{}', 1, $2)",
        "INSERT INTO blok_run_events (run_id, generation, step_key, kind, at_ms)
         VALUES ($1, 1, 's', 'succeeded', $2)",
        "INSERT INTO blok_run_undos (run_id, seq, step_key, payload_json)
         VALUES ($1, $2, 's', '{}')",
        "INSERT INTO blok_run_signals (run_id, dedupe_key, name, payload_json, at_ms)
         VALUES ($1, 'k', 'paid', '{}', $2)",
    ] {
        exec(store, sql, &p(&[json!(id), json!(at)])).await;
    }
    trace(store, id, at).await;
}

async fn trace(store: &SqlStore, id: &str, at: u64) {
    exec(
        store,
        "INSERT INTO blok_trace_runs (run_id, workflow_id, ok, duration_ms, started_at_ms)
         VALUES ($1, 'wf@1', 1, 1.5, $2)",
        &[json!(id), json!(at)],
    )
    .await;
    exec(
        store,
        "INSERT INTO blok_trace_spans (run_id, seq, span_json, recorded_at_ms)
         VALUES ($1, 1, '{}', $2)",
        &[json!(id), json!(at)],
    )
    .await;
}

async fn plan(store: &SqlStore, hash: &str, workflow: &str, at: u64) {
    exec(
        store,
        "INSERT INTO blok_workflow_plans (plan_hash, workflow_id, ir_json, created_at_ms)
         VALUES ($1, $2, '{}', $3)",
        &[json!(hash), json!(workflow), json!(at)],
    )
    .await;
}

async fn idem(store: &SqlStore, key: &str, expires: Option<u64>) {
    exec(
        store,
        "INSERT INTO blok_idempotency (workflow, step_id, runtime_kind, idem_key, value_json,
            expires_at_ms) VALUES ('wf@1', 's', 'nodejs', $1, '{}', CAST($2 AS BIGINT))",
        &[json!(key), json!(expires)],
    )
    .await;
}

async fn job(store: &SqlStore, id: &str, status: &str, at: u64) {
    exec(
        store,
        "INSERT INTO blok_dispatch (id, queue, payload_json, status, attempts, created_at_ms)
         VALUES ($1, 'q', '{}', $2, 1, $3)",
        &[json!(id), json!(status), json!(at)],
    )
    .await;
}

async fn lease(store: &SqlStore, owner: &str, expires: u64) {
    exec(
        store,
        "INSERT INTO blok_leases (scope, lease_key, owner_id, expires_at_ms)
         VALUES ('queue', 'k', $1, $2)",
        &[json!(owner), json!(expires)],
    )
    .await;
}

async fn ids(store: &SqlStore, sql: &str) -> Vec<String> {
    exec(store, sql, &[])
        .await
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap().to_owned())
        .collect()
}

const KEPT_RUNS: [&str; 6] = [
    "done-new",
    "queued-old",
    "running-old",
    "stuck-old",
    "unwinding-old",
    "waiting-old",
];

async fn seed(store: &SqlStore) {
    for (id, status) in [
        ("done-old", "completed"),
        ("failed-old", "failed"),
        ("compensated-old", "compensated"),
        ("abandoned-old", "abandoned"),
        ("cancelled-old", "cancelled"),
        // Not finished, however old: running, suspended, blocked on its key, mid-undo, stuck.
        ("running-old", "running"),
        ("waiting-old", "waiting"),
        ("queued-old", "queued"),
        ("unwinding-old", "unwinding"),
        ("stuck-old", "stuck"),
    ] {
        let plan_of = match id {
            "done-old" => Some("a-old"),
            "running-old" => Some("b-old"),
            _ => None,
        };
        run(store, id, status, OLD, plan_of).await;
    }
    run(store, "done-new", "completed", RECENT, None).await;
    trace(store, "trace-old", OLD).await;
    trace(store, "trace-new", RECENT).await;
    plan(store, "a-old", "a@1", OLD).await;
    plan(store, "a-new", "a@1", OLD + 1).await;
    plan(store, "b-old", "b@1", OLD).await;
    plan(store, "b-new", "b@1", OLD + 1).await;
    plan(store, "c-recent", "c@1", RECENT).await;
    plan(store, "c-recent2", "c@1", RECENT + 1).await;
    idem(store, "expired", Some(NOW - 1)).await;
    idem(store, "live", Some(NOW + DAY)).await;
    idem(store, "forever", None).await;
}

async fn seed_jobs_leases_and_counts(store: &SqlStore) {
    job(store, "ran-old", "completed", OLD).await;
    job(store, "ran-new", "completed", RECENT).await;
    job(store, "pending-old", "pending", OLD).await;
    // Two owners of one key: only the dead one's row goes.
    lease(store, "dead", NOW - 1).await;
    lease(store, "live", NOW + 1).await;
    durations(store, "gone@1", NOW - 8 * DAY).await;
    durations(store, "kept@1", NOW - 8 * DAY + 600_000).await;
}

async fn keeps_live_jobs_leases_and_counts(store: &SqlStore) {
    let jobs = "SELECT id FROM blok_dispatch ORDER BY id";
    assert_eq!(ids(store, jobs).await, ["pending-old", "ran-new"]);
    let leases = "SELECT owner_id AS id FROM blok_leases";
    assert_eq!(ids(store, leases).await, ["live"]);
    let counted = "SELECT workflow_id AS id FROM blok_run_durations";
    assert_eq!(ids(store, counted).await, ["kept@1"]);
}

/// BLOK-406: the counts of runs by duration stay 8 days, whatever the age of the traces.
async fn durations(store: &SqlStore, workflow: &str, at: u64) {
    exec(
        store,
        "INSERT INTO blok_run_durations VALUES
            ($1, $2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, NULL, NULL, NULL, NULL, NULL)",
        &[json!(at), json!(workflow)],
    )
    .await;
}

async fn deletes_only_what_it_should(store: &SqlStore) {
    seed(store).await;
    seed_jobs_leases_and_counts(store).await;
    let report = store.retention_pass(CUTOFF, NOW).await.unwrap();
    assert_eq!(
        report,
        RetentionReport {
            runs: 5,
            traces: 1,
            plans: 1,
            idempotency: 2,
            jobs: 2,
        }
    );
    let kept = |table: &str| format!("SELECT DISTINCT run_id AS id FROM {table} ORDER BY id");
    assert_eq!(ids(store, &kept("blok_runs")).await, KEPT_RUNS);
    for table in [
        "blok_run_steps",
        "blok_run_events",
        "blok_run_undos",
        "blok_run_signals",
    ] {
        assert_eq!(ids(store, &kept(table)).await, KEPT_RUNS, "{table}");
    }
    keeps_live_jobs_leases_and_counts(store).await;
    let mut traced: Vec<&str> = KEPT_RUNS.to_vec();
    traced.push("trace-new");
    traced.sort_unstable();
    for table in ["blok_trace_runs", "blok_trace_spans"] {
        assert_eq!(ids(store, &kept(table)).await, traced, "{table}");
    }
    assert_eq!(
        ids(
            store,
            "SELECT plan_hash AS id FROM blok_workflow_plans ORDER BY id"
        )
        .await,
        ["a-new", "b-new", "b-old", "c-recent", "c-recent2"]
    );
    assert_eq!(
        ids(
            store,
            "SELECT idem_key AS id FROM blok_idempotency ORDER BY id"
        )
        .await,
        ["forever", "live"]
    );
    // A second pass finds nothing.
    let again = store.retention_pass(CUTOFF, NOW).await.unwrap();
    assert!(again.is_empty(), "{again:?}");
}

/// Traces with an age of their own go before their runs; an open run keeps its trace (BLOK-242).
async fn deletes_traces_before_their_runs(store: &SqlStore) {
    run(store, "tr-done", "completed", OLD, None).await;
    run(store, "tr-failed", "failed", OLD, None).await;
    run(store, "tr-open", "running", OLD, None).await;
    run(store, "tr-new", "completed", RECENT, None).await;
    trace(store, "tr-no-journal", OLD).await;
    let step = store.trace_retention_step(CUTOFF).await.unwrap();
    assert_eq!(
        step,
        RetentionReport {
            traces: 3,
            ..RetentionReport::default()
        }
    );
    let kept = |table: &str| {
        format!("SELECT run_id AS id FROM {table} WHERE run_id LIKE 'tr-%' ORDER BY id")
    };
    for table in ["blok_trace_runs", "blok_trace_spans"] {
        assert_eq!(
            ids(store, &kept(table)).await,
            ["tr-new", "tr-open"],
            "{table}"
        );
    }
    for table in [
        "blok_runs",
        "blok_run_steps",
        "blok_run_events",
        "blok_run_undos",
    ] {
        assert_eq!(
            ids(store, &kept(table)).await,
            ["tr-done", "tr-failed", "tr-new", "tr-open"],
            "{table}"
        );
    }
    assert!(store.trace_retention_step(CUTOFF).await.unwrap().is_empty());
}

/// BLOK-384: a plain run's trace goes first; a failure's, a durable run's and a new one's stay.
async fn deletes_plain_traces_first(store: &SqlStore) {
    run(store, "pl-durable", "completed", OLD, None).await;
    trace(store, "pl-plain", OLD).await;
    trace(store, "pl-new", RECENT).await;
    trace(store, "pl-failed", OLD).await;
    let failed = "UPDATE blok_trace_runs SET ok = 0 WHERE run_id = $1";
    exec(store, failed, &[json!("pl-failed")]).await;
    store.plain_trace_retention_step(CUTOFF).await.unwrap();
    for table in ["blok_trace_runs", "blok_trace_spans"] {
        let kept = format!("SELECT run_id AS id FROM {table} WHERE run_id LIKE 'pl-%' ORDER BY id");
        assert_eq!(
            ids(store, &kept).await,
            ["pl-durable", "pl-failed", "pl-new"],
            "{table}"
        );
    }
}

/// More than a batch: a step deletes one batch, a pass all of them.
async fn deletes_in_batches(store: &SqlStore) {
    let total = RETENTION_BATCH * 2 + 234;
    exec(
        store,
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < $1)
         INSERT INTO blok_runs (run_id, workflow_id, status, input_json, created_at_ms, updated_at_ms)
         SELECT 'bulk-' || CAST(i AS TEXT), 'wf@1', 'completed', '{}', $2, $2 FROM n",
        &[json!(total), json!(OLD)],
    )
    .await;
    let step = store.retention_step(CUTOFF, NOW).await.unwrap();
    assert_eq!(step.runs, RETENTION_BATCH);
    let pass = store.retention_pass(CUTOFF, NOW).await.unwrap();
    assert_eq!(step.runs + pass.runs, total);
    assert_eq!(
        exec(store, "SELECT COUNT(*) AS n FROM blok_runs", &[]).await,
        json!([{ "n": 0 }])
    );
}

#[tokio::test]
async fn sqlite_retention_deletes_only_what_it_should() {
    let store = SqlStore::in_memory_sqlite().await.unwrap();
    deletes_only_what_it_should(&store).await;
    store.close().await;
    let store = SqlStore::in_memory_sqlite().await.unwrap();
    deletes_in_batches(&store).await;
    store.close().await;
    let store = SqlStore::in_memory_sqlite().await.unwrap();
    deletes_traces_before_their_runs(&store).await;
    deletes_plain_traces_first(&store).await;
    store.close().await;
}

/// Host migration 19 dropped the index on every run's status: what looks for unfinished runs on
/// Postgres must fit a partial index, or it reads every finished run (BLOK-242).
async fn reads_unfinished_runs_through_indexes(store: &SqlStore) {
    let statement = |sql: String| SqlStatement {
        sql,
        params: Vec::new(),
        expect: None,
    };
    for status in [
        "IN ('running', 'waiting', 'unwinding')",
        "IN ('running', 'waiting')",
        "= 'queued'",
    ] {
        let sql = format!("EXPLAIN SELECT workflow_id FROM blok_runs WHERE status {status}");
        // One transaction: an empty table is read whole unless told otherwise.
        let no_scan = "SET LOCAL enable_seqscan = off".to_owned();
        let out = store
            .run(&[statement(no_scan), statement(sql)])
            .await
            .unwrap();
        let plan = format!("{:?}", out[1].rows);
        assert!(plan.contains("Index"), "{status}: {plan}");
    }
}

#[tokio::test]
async fn postgres_retention_deletes_only_what_it_should_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let admin = SqlStore::connect(&dsn).await.unwrap();
    for case in 0..3 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let schema = format!("blok_ret_{case}_{nanos}");
        exec(&admin, &format!("CREATE SCHEMA {schema}"), &[]).await;
        let sep = if dsn.contains('?') { '&' } else { '?' };
        let url = format!("{dsn}{sep}options=-c%20search_path%3D{schema}");
        let store = SqlStore::connect(&url).await.unwrap();
        if case == 0 {
            deletes_only_what_it_should(&store).await;
        } else if case == 1 {
            deletes_in_batches(&store).await;
        } else {
            deletes_traces_before_their_runs(&store).await;
            deletes_plain_traces_first(&store).await;
            reads_unfinished_runs_through_indexes(&store).await;
        }
        store.close().await;
        exec(&admin, &format!("DROP SCHEMA {schema} CASCADE"), &[]).await;
    }
    admin.close().await;
}
