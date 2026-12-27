//! Host schema migrations (ADR 0022, P0-1): recorded once per version, an older database upgrades
//! keeping its rows, and stores migrating one database at once record each version once.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use blok_engine::{SqlGateway, SqlStatement};
use blok_store_sql::SqlStore;
use serde_json::{Value, json};

fn st(sql: &str) -> SqlStatement {
    SqlStatement {
        sql: sql.to_owned(),
        params: Vec::new(),
        expect: None,
    }
}

async fn rows(store: &SqlStore, sql: &str) -> Value {
    let out = store.run(&[st(sql)]).await.unwrap();
    Value::Array(out[0].rows.iter().cloned().map(Value::Object).collect())
}

/// What a fresh database records: every host migration this blokctl knows.
async fn all_migrations() -> Value {
    let fresh = SqlStore::in_memory_sqlite().await.unwrap();
    let all = host_migrations(&fresh).await;
    fresh.close().await;
    all
}

async fn host_migrations(store: &SqlStore) -> Value {
    rows(
        store,
        "SELECT scope, version, name FROM blok_schema_migrations ORDER BY version",
    )
    .await
}

fn temp_sqlite(tag: &str) -> (std::path::PathBuf, String) {
    let path = std::env::temp_dir().join(format!("blok-mig-{tag}-{}.sqlite", std::process::id()));
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    let url = format!("sqlite://{}?mode=rwc", path.display());
    (path, url)
}

/// What turns a migrated database back into one written before migrations and before `auth_json`,
/// with a run in it.
const LEGACY: &[&str] = &[
    "DROP TABLE blok_schema_migrations",
    "DROP TABLE blok_secrets",
    "DROP TABLE blok_secret_versions",
    "DROP TABLE blok_secret_reads",
    "DROP TABLE blok_secret_read_cuts",
    "DROP TABLE blok_secret_audit",
    "DROP TABLE blok_studio_keys",
    "DROP TABLE blok_studio_sessions",
    "DROP TABLE blok_studio_failures",
    "DROP TABLE blok_studio_acts",
    "DROP TABLE blok_studio_asks",
    "DROP TABLE blok_studio_apps",
    "DROP TABLE blok_locks",
    "DROP TABLE blok_limits",
    "DROP TABLE blok_once",
    "DROP TABLE blok_counters",
    "DROP TABLE blok_accounts",
    "DROP TABLE blok_account_logins",
    "DROP TABLE blok_streams",
    "DROP TABLE blok_stream_heads",
    "DROP TABLE blok_stream_records",
    "DROP TABLE blok_stream_offsets",
    "DROP INDEX blok_dispatch_ranked",
    "DROP INDEX blok_dispatch_live",
    "DROP INDEX blok_dispatch_completed",
    "DROP TABLE blok_dispatch_dead",
    "DROP INDEX blok_dispatch_fair",
    "DROP INDEX blok_dispatch_fair_due",
    "DROP INDEX blok_dispatch_fair_ttl",
    "DROP INDEX blok_dispatch_fair_running",
    "DROP TABLE blok_queue_limits",
    "ALTER TABLE blok_dispatch DROP COLUMN grp",
    "ALTER TABLE blok_dispatch DROP COLUMN slot",
    "ALTER TABLE blok_dispatch DROP COLUMN pool",
    "ALTER TABLE blok_dispatch DROP COLUMN order_ms",
    "ALTER TABLE blok_dispatch DROP COLUMN also_json",
    "ALTER TABLE blok_dispatch DROP COLUMN priority",
    "ALTER TABLE blok_dispatch DROP COLUMN expires_at_ms",
    "ALTER TABLE blok_dispatch DROP COLUMN max_attempts",
    "ALTER TABLE blok_dispatch DROP COLUMN last_error_json",
    "ALTER TABLE blok_dispatch DROP COLUMN run_after_ms",
    "DROP TABLE blok_workflow_plans",
    "DROP TABLE blok_trace_external_spans",
    "DROP INDEX blok_trace_runs_trace",
    "ALTER TABLE blok_trace_runs DROP COLUMN trace_id",
    "ALTER TABLE blok_trace_runs DROP COLUMN parent_span_id",
    "DROP TABLE blok_run_tags",
    "DROP TABLE blok_run_numbers",
    "DROP TABLE blok_run_durations",
    "DROP INDEX blok_trace_runs_plain",
    "DROP INDEX blok_trace_runs_plain_of",
    "DROP INDEX blok_trace_runs_plain_failed",
    "ALTER TABLE blok_trace_runs DROP COLUMN started_by",
    "ALTER TABLE blok_trace_runs DROP COLUMN subject",
    "ALTER TABLE blok_trace_runs DROP COLUMN durable",
    "DROP TABLE blok_run_events",
    "DROP TABLE blok_run_signals",
    "DROP TABLE blok_run_steps",
    "DROP TABLE blok_runs",
    "CREATE TABLE blok_runs (
            run_id TEXT PRIMARY KEY, workflow_id TEXT NOT NULL, status TEXT NOT NULL,
            input_json TEXT NOT NULL, output_json TEXT, error_text TEXT, wakeup_step_key TEXT,
            wakeup_at_ms BIGINT, created_at_ms BIGINT NOT NULL, updated_at_ms BIGINT NOT NULL)",
    "INSERT INTO blok_runs (run_id, workflow_id, status, input_json, created_at_ms, updated_at_ms)
         VALUES ('r1', 'orders/place@1', 'completed', '{}', 1, 1)",
];

/// Turns a migrated database back into one written before migrations and before `auth_json`, with
/// a run in it.
async fn make_legacy(store: &SqlStore) {
    for sql in LEGACY {
        store.run(&[st(sql)]).await.unwrap();
    }
}

async fn assert_upgrades_keeping_rows(url: &str) {
    let first = SqlStore::connect(url).await.unwrap();
    for column in ["next_at_ms", "next_for"] {
        let sql = format!("ALTER TABLE blok_stream_sources DROP COLUMN {column}");
        first.run(&[st(&sql)]).await.unwrap();
    }
    make_legacy(&first).await;
    first.close().await;

    let upgraded = SqlStore::connect(url).await.unwrap();
    assert_eq!(host_migrations(&upgraded).await, all_migrations().await);
    assert_eq!(
        rows(&upgraded, "SELECT run_id, status, auth_json FROM blok_runs").await,
        json!([{ "run_id": "r1", "status": "completed", "auth_json": null }])
    );
    upgraded.close().await;
}

#[tokio::test]
async fn sqlite_records_each_host_migration_once() {
    let store = SqlStore::in_memory_sqlite().await.unwrap();
    let expected = json!([
        { "scope": "host", "version": 1, "name": "initial" },
        { "scope": "host", "version": 2, "name": "stored_plans" },
        { "scope": "host", "version": 3, "name": "run_leases" },
        { "scope": "host", "version": 4, "name": "run_events" },
        { "scope": "host", "version": 5, "name": "run_signals" },
        { "scope": "host", "version": 6, "name": "app_migrations_and_retention" },
        { "scope": "host", "version": 7, "name": "delayed_jobs" },
        { "scope": "host", "version": 8, "name": "concurrency_nodes" },
        { "scope": "host", "version": 9, "name": "wake_notify" },
        { "scope": "host", "version": 10, "name": "queue_model_2" },
        { "scope": "host", "version": 11, "name": "child_runs" },
        { "scope": "host", "version": 12, "name": "run_deadlines" },
        { "scope": "host", "version": 13, "name": "run_abandon" },
        { "scope": "host", "version": 14, "name": "streams" },
        { "scope": "host", "version": 15, "name": "kv" },
        { "scope": "host", "version": 16, "name": "outside_spans" },
        { "scope": "host", "version": 17, "name": "alerting" },
        { "scope": "host", "version": 18, "name": "signal_dedupe" },
        { "scope": "host", "version": 19, "name": "fewer_run_index_writes" },
        { "scope": "host", "version": 20, "name": "live_queue_index" },
        { "scope": "host", "version": 21, "name": "stream_sources" },
        { "scope": "host", "version": 22, "name": "fair_queues" },
        { "scope": "host", "version": 23, "name": "wake_after_commit" },
        { "scope": "host", "version": 24, "name": "socket_presence" },
        { "scope": "host", "version": 25, "name": "run_durations" },
        { "scope": "host", "version": 26, "name": "run_cancel" },
        { "scope": "host", "version": 27, "name": "run_retry_of" },
        { "scope": "host", "version": 28, "name": "secrets" },
        { "scope": "host", "version": 29, "name": "accounts" },
        { "scope": "host", "version": 30, "name": "run_failures" },
        { "scope": "host", "version": 31, "name": "run_waited" },
        { "scope": "host", "version": 32, "name": "run_search" },
        { "scope": "host", "version": 33, "name": "ai_usage" },
        { "scope": "host", "version": 34, "name": "stream_replays" },
        { "scope": "host", "version": 35, "name": "connection_refusals" },
        { "scope": "host", "version": 36, "name": "releases" },
        { "scope": "host", "version": 37, "name": "source_next_call" },
        { "scope": "host", "version": 38, "name": "studio_access" },
        { "scope": "host", "version": 39, "name": "run_durations_finer" },
        { "scope": "host", "version": 40, "name": "studio_asks" }
    ]);
    assert_eq!(host_migrations(&store).await, expected);
    store.migrate().await.unwrap();
    assert_eq!(host_migrations(&store).await, expected);
    store.close().await;
}

#[tokio::test]
async fn sqlite_database_from_before_migrations_upgrades_and_keeps_its_rows() {
    let (path, url) = temp_sqlite("legacy");
    assert_upgrades_keeping_rows(&url).await;
    let _ = std::fs::remove_file(path);
}

#[tokio::test]
async fn sqlite_stores_migrating_one_file_at_once_record_each_version_once() {
    let (path, url) = temp_sqlite("race");
    let boots = (0..6).map(|_| {
        let url = url.clone();
        tokio::spawn(async move { SqlStore::connect(&url).await })
    });
    let stores: Vec<SqlStore> = futures::future::join_all(boots)
        .await
        .into_iter()
        .map(|boot| boot.unwrap().unwrap())
        .collect();
    assert_eq!(host_migrations(&stores[0]).await, all_migrations().await);
    for store in stores {
        store.close().await;
    }
    let _ = std::fs::remove_file(path);
}

#[tokio::test]
async fn postgres_database_from_before_migrations_upgrades_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let schema = format!("blok_mig_{nanos}");
    let admin = SqlStore::connect(&dsn).await.unwrap();
    admin
        .run(&[st(&format!("CREATE SCHEMA {schema}"))])
        .await
        .unwrap();
    let sep = if dsn.contains('?') { '&' } else { '?' };
    assert_upgrades_keeping_rows(&format!("{dsn}{sep}options=-c%20search_path%3D{schema}")).await;
    admin
        .run(&[st(&format!("DROP SCHEMA {schema} CASCADE"))])
        .await
        .unwrap();
}
