//! Verifies unified `SqlStore` against the shared 6-trait LSP Conformance & Disk Crash-Replay Suite.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use blok_engine::{SqlGateway, SqlStatement};
use blok_store_memory::conformance::{
    assert_all_store_traits_conformance, assert_durable_crash_replay_wait_and_undo,
    assert_failed_runs_start_the_workflows_that_hear, assert_run_search_conformance,
    assert_runs_can_be_cancelled, assert_runs_have_a_timeout,
};
use blok_store_sql::SqlStore;
use serde_json::{Value, json};

#[tokio::test]
async fn sqlite_in_memory_passes_all_six_isp_traits_conformance() {
    let store = SqlStore::in_memory_sqlite().await.unwrap();
    assert_all_store_traits_conformance(&store).await;
    store.close().await;
}

#[tokio::test]
async fn sqlite_disk_backed_passes_sigkill_crash_replay_durable_wait_and_lifo_undo() {
    let db_path =
        std::env::temp_dir().join(format!("blok-sql-chaos-{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&db_path);
    let url = format!("sqlite://{}?mode=rwc", db_path.display());

    // Every simulated crash completely drops the previous Engine + SqlStore connection pool
    // and opens a brand-new SqlStore against the same SQLite file on disk!
    Box::pin(assert_durable_crash_replay_wait_and_undo(|| {
        let dsn = url.clone();
        async move { SqlStore::connect(&dsn).await.unwrap() }
    }))
    .await;

    let _ = std::fs::remove_file(&db_path);
}

#[tokio::test]
async fn postgres_passes_conformance_and_crash_replay_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let store = SqlStore::connect(&dsn).await.unwrap();
    assert_all_store_traits_conformance(&store).await;
    exercise_sql_gateway(&store).await;
    store.close().await;

    Box::pin(assert_durable_crash_replay_wait_and_undo(|| {
        let url = dsn.clone();
        async move { SqlStore::connect(&url).await.unwrap() }
    }))
    .await;
}

#[tokio::test]
async fn sqlite_finds_runs() {
    let store = SqlStore::in_memory_sqlite().await.unwrap();
    assert_run_search_conformance(&store).await;
    store.close().await;
}

/// In a schema of its own: the open runs of the suite are not for other tests' workers.
#[tokio::test]
async fn postgres_finds_runs_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let admin = SqlStore::connect(&dsn).await.unwrap();
    let schema = format!("blok_find_{}", std::process::id());
    let create = st(&format!("CREATE SCHEMA {schema}"), json!([]));
    admin.run(&[create]).await.unwrap();
    let sep = if dsn.contains('?') { '&' } else { '?' };
    let url = format!("{dsn}{sep}options=-c%20search_path%3D{schema}");
    let store = SqlStore::connect(&url).await.unwrap();
    assert_run_search_conformance(&store).await;
    store.close().await;
    let drop = st(&format!("DROP SCHEMA {schema} CASCADE"), json!([]));
    admin.run(&[drop]).await.unwrap();
}

/// Replicas booting together on a fresh Postgres all come up: `CREATE ... IF NOT EXISTS` alone
/// races across sessions in the catalog (duplicate key on `pg_type`).
#[tokio::test]
async fn postgres_migrate_survives_replicas_booting_together_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let schema = format!("blok_boot_{nanos}");
    let admin = SqlStore::connect(&dsn).await.unwrap();
    let create = st(&format!("CREATE SCHEMA {schema}"), json!([]));
    admin.run(&[create]).await.unwrap();
    let sep = if dsn.contains('?') { '&' } else { '?' };
    let url = format!("{dsn}{sep}options=-c%20search_path%3D{schema}");
    let boots = (0..8).map(|_| {
        let url = url.clone();
        tokio::spawn(async move { SqlStore::connect(&url).await.map(|_| ()) })
    });
    let booted = futures::future::join_all(boots).await;
    let recorded = format!("SELECT COUNT(*) AS c FROM {schema}.blok_schema_migrations");
    let count = admin.run(&[st(&recorded, json!([]))]).await.unwrap()[0].rows[0]["c"].clone();
    let drop = st(&format!("DROP SCHEMA {schema} CASCADE"), json!([]));
    admin.run(&[drop]).await.unwrap();
    for boot in booted {
        boot.unwrap().unwrap();
    }
    let fresh = SqlStore::in_memory_sqlite().await.unwrap();
    let all = "SELECT COUNT(*) AS c FROM blok_schema_migrations";
    let all = fresh.run(&[st(all, json!([]))]).await.unwrap()[0].rows[0]["c"].clone();
    assert_eq!(count, all, "each host migration is recorded once");
}

/// Replicas creating a handler's table at once all succeed, so handlers need no retry: `ctx.sql`
/// DDL on Postgres takes the schema lock, in a batch or on its own.
#[tokio::test]
async fn postgres_ctx_sql_ddl_survives_replicas_creating_a_table_together_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let table = format!("blok_ddl_{nanos}");
    let create = format!("CREATE TABLE IF NOT EXISTS {table} (id TEXT PRIMARY KEY, n BIGINT)");
    let index = format!("CREATE INDEX IF NOT EXISTS {table}_n ON {table} (n)");
    let store = std::sync::Arc::new(SqlStore::connect(&dsn).await.unwrap());
    let runs = (0..8).map(|i| {
        let store = std::sync::Arc::clone(&store);
        let mut batch = vec![st(&create, json!([]))];
        if i % 2 == 0 {
            batch.push(st(&index, json!([])));
        }
        tokio::spawn(async move { store.run(&batch).await.map(|_| ()) })
    });
    let created = futures::future::join_all(runs).await;
    let concurrently =
        format!("CREATE INDEX CONCURRENTLY IF NOT EXISTS {table}_id ON {table} (id)");
    store.run(&[st(&concurrently, json!([]))]).await.unwrap();
    let drop = st(&format!("DROP TABLE {table}"), json!([]));
    store.run(&[drop]).await.unwrap();
    for run in created {
        run.unwrap().unwrap();
    }
}

fn st(sql: &str, params: Value) -> SqlStatement {
    SqlStatement {
        sql: sql.to_owned(),
        params: serde_json::from_value(params).unwrap(),
        expect: None,
    }
}

/// `SqlGateway` (ADR 0020): typed params and rows, one transaction per batch.
async fn exercise_sql_gateway(store: &SqlStore) {
    store
        .run(&[st("DROP TABLE IF EXISTS gw_items", json!([]))])
        .await
        .unwrap();
    let ddl = st(
        "CREATE TABLE IF NOT EXISTS gw_items (id TEXT PRIMARY KEY, n BIGINT NOT NULL, \
         score DOUBLE PRECISION, note TEXT)",
        json!([]),
    );
    store.run(&[ddl]).await.unwrap();
    let insert = "INSERT INTO gw_items (id, n, score, note) VALUES ($1, $2, $3, $4)";
    let out = store
        .run(&[
            st(insert, json!(["a", 1, 1.5, "x"])),
            st(insert, json!(["b", 2, 2.5, null])),
        ])
        .await
        .unwrap();
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].rows_affected, 1);

    let rows = &store
        .run(&[st(
            "SELECT id, n, score, note FROM gw_items WHERE n >= $1 ORDER BY id",
            json!([1]),
        )])
        .await
        .unwrap()[0]
        .rows;
    assert_eq!(
        Value::Array(rows.iter().cloned().map(Value::Object).collect()),
        json!([
            { "id": "a", "n": 1, "score": 1.5, "note": "x" },
            { "id": "b", "n": 2, "score": 2.5, "note": null }
        ])
    );

    // A failing statement rolls the whole batch back.
    let err = store
        .run(&[
            st(insert, json!(["c", 3, 0.0, "kept?"])),
            st(insert, json!(["a", 9, 0.0, "duplicate"])),
        ])
        .await
        .unwrap_err();
    assert_eq!(
        err.code, "sql_constraint_failed",
        "a duplicate key is an answer, not an outage"
    );
    let count = &store
        .run(&[st("SELECT COUNT(*) AS c FROM gw_items", json!([]))])
        .await
        .unwrap()[0]
        .rows[0];
    assert_eq!(count["c"], 2);

    exercise_sql_read(store, insert).await;
    store
        .run(&[st("DROP TABLE gw_items", json!([]))])
        .await
        .unwrap();
}

/// `read` (db.read nodes) answers queries and refuses writes, alone or in a batch; a refused read
/// leaves the database writable for `run`. `gw_items` holds two rows.
async fn exercise_sql_read(store: &SqlStore, insert: &str) {
    let read = store
        .read(&[st("SELECT COUNT(*) AS c FROM gw_items", json!([]))])
        .await
        .unwrap();
    assert_eq!(read[0].rows[0]["c"], 2);
    for batch in [
        vec![st(insert, json!(["r", 7, 0.0, "read-only?"]))],
        vec![
            st("SELECT 1 AS one", json!([])),
            st("DELETE FROM gw_items", json!([])),
        ],
    ] {
        assert_eq!(
            store.read(&batch).await.unwrap_err().code,
            "store_sql_error"
        );
    }
    // A read its caller abandons mid-query (a step timeout) still leaves the database writable.
    let slow = [st(
        "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 300000) \
         SELECT COUNT(*) AS n FROM c",
        json!([]),
    )];
    let abandoned = tokio::time::timeout(Duration::from_millis(1), store.read(&slow)).await;
    assert!(
        abandoned.is_err(),
        "the read should still be running after 1 ms"
    );
    store
        .run(&[st(insert, json!(["w", 8, 0.0, "after read"]))])
        .await
        .unwrap();
    let count = &store
        .read(&[st("SELECT COUNT(*) AS c FROM gw_items", json!([]))])
        .await
        .unwrap()[0]
        .rows[0];
    assert_eq!(count["c"], 3);
}

#[tokio::test]
async fn sql_gateway_runs_statements_and_rolls_back_a_failed_batch_on_sqlite() {
    exercise_sql_gateway(&SqlStore::in_memory_sqlite().await.unwrap()).await;
}

#[tokio::test]
async fn sqlite_stops_a_run_when_asked() {
    let path = std::env::temp_dir().join(format!("blok-sql-cancel-{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let url = format!("sqlite://{}?mode=rwc", path.display());
    assert_runs_can_be_cancelled(|| async { SqlStore::connect(&url).await.unwrap() }).await;
    assert_runs_have_a_timeout(|| async { SqlStore::connect(&url).await.unwrap() }).await;
    let _ = std::fs::remove_file(&path);
}

/// In a schema of its own: the suite claims whatever run is due, other tests' included.
#[tokio::test]
async fn postgres_stops_a_run_when_asked_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let schema = format!("blok_cancel_{}", std::process::id());
    let admin = SqlStore::connect(&dsn).await.unwrap();
    let drop = st(
        &format!("DROP SCHEMA IF EXISTS {schema} CASCADE"),
        json!([]),
    );
    let create = st(&format!("CREATE SCHEMA {schema}"), json!([]));
    admin.run(&[drop.clone(), create]).await.unwrap();
    let sep = if dsn.contains('?') { '&' } else { '?' };
    let url = format!("{dsn}{sep}options=-c%20search_path%3D{schema}");
    assert_runs_can_be_cancelled(|| async { SqlStore::connect(&url).await.unwrap() }).await;
    assert_runs_have_a_timeout(|| async { SqlStore::connect(&url).await.unwrap() }).await;
    admin.run(&[drop]).await.unwrap();
}

#[tokio::test]
async fn sqlite_tells_of_failed_runs() {
    let path =
        std::env::temp_dir().join(format!("blok-sql-failures-{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let url = format!("sqlite://{}?mode=rwc", path.display());
    assert_failed_runs_start_the_workflows_that_hear(|| async {
        SqlStore::connect(&url).await.unwrap()
    })
    .await;
    let _ = std::fs::remove_file(&path);
}

/// In a schema of its own: the suite claims whatever run is due, other tests' included.
#[tokio::test]
async fn postgres_tells_of_failed_runs_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let schema = format!("blok_failures_{}", std::process::id());
    let admin = SqlStore::connect(&dsn).await.unwrap();
    let drop = st(
        &format!("DROP SCHEMA IF EXISTS {schema} CASCADE"),
        json!([]),
    );
    let create = st(&format!("CREATE SCHEMA {schema}"), json!([]));
    admin.run(&[drop.clone(), create]).await.unwrap();
    let sep = if dsn.contains('?') { '&' } else { '?' };
    let url = format!("{dsn}{sep}options=-c%20search_path%3D{schema}");
    assert_failed_runs_start_the_workflows_that_hear(|| async {
        SqlStore::connect(&url).await.unwrap()
    })
    .await;
    admin.run(&[drop]).await.unwrap();
}
