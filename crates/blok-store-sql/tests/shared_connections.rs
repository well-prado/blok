//! What a store leaves on a server connection somebody else gets next, and what it does when its
//! own waits little for a lock (BLOK-503).
#![allow(clippy::unwrap_used)]

use std::time::Duration;

use blok_engine::{RunFacts, SqlGateway, SqlStatement, TraceRun, TraceStore};
use blok_store_sql::SqlStore;
use serde_json::{Value, json};
use sqlx::{Connection, Row};

fn statement(sql: &str, params: Vec<Value>) -> SqlStatement {
    SqlStatement {
        sql: sql.to_owned(),
        params,
        expect: None,
    }
}

/// Through a pooler in transaction mode (`BLOK_TEST_POOLED_POSTGRES_URL`), each transaction may
/// get any server connection: none may have kept a lock wait the store chose for itself.
#[tokio::test]
async fn a_pooled_server_connection_keeps_no_lock_wait_when_dsn_configured() {
    let Ok(pooled) = std::env::var("BLOK_TEST_POOLED_POSTGRES_URL") else {
        return;
    };
    let store = SqlStore::connect(&pooled).await.unwrap();
    for n in 0..20 {
        // Each is a statement not described before; one is refused, one is cast.
        let refused = format!("SELECT nothing_{n} FROM nowhere");
        store.run(&[statement(&refused, vec![])]).await.unwrap_err();
        let cast = format!("SELECT $1 + {n} AS n");
        let cast = statement(&cast, vec![json!("1")]);
        store.run(&[cast]).await.unwrap();
        let shown = format!("SELECT current_setting('lock_timeout') AS wait_{n}");
        let shown = store.run(&[statement(&shown, vec![])]).await.unwrap();
        assert_eq!(shown[0].rows[0][&format!("wait_{n}")], json!("0"));
    }
    store.close().await;
}

/// Replicas that stop together meet at the rows of the runs' counts: one that waits little for a
/// lock keeps its counts until its turn comes.
#[tokio::test]
async fn counts_wait_for_their_turn_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let workflow = "workflows/takes-turns@1";
    let joint = if dsn.contains('?') { '&' } else { '?' };
    let hasty = format!("{dsn}{joint}options=-c%20lock_timeout%3D50");
    let store = SqlStore::connect(&hasty).await.unwrap();
    let mut other = sqlx::postgres::PgConnection::connect(&dsn).await.unwrap();
    sqlx::query("DELETE FROM blok_run_durations WHERE workflow_id = $1")
        .bind(workflow)
        .execute(&mut other)
        .await
        .unwrap();
    let save = async |id: &str| {
        let run = TraceRun {
            run_id: format!("{workflow}:{id}"),
            workflow_id: workflow.to_owned(),
            ok: true,
            error_code: None,
            duration_ms: 1.0,
            started_at_ms: 1_000,
            trace_id: None,
            parent_span_id: None,
            facts: RunFacts::default(),
        };
        store.save_whole_run(run, Vec::new()).await.unwrap();
    };
    save("first").await;
    store.flush().await.unwrap();
    save("second").await;
    let mut held = other.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM blok_run_durations WHERE workflow_id = $1 FOR UPDATE")
        .bind(workflow)
        .execute(&mut *held)
        .await
        .unwrap();
    let (flushed, ()) = tokio::join!(store.flush(), async {
        tokio::time::sleep(Duration::from_millis(400)).await;
        held.rollback().await.unwrap();
    });
    flushed.unwrap();
    let counted: i64 = sqlx::query("SELECT ms_1 FROM blok_run_durations WHERE workflow_id = $1")
        .bind(workflow)
        .fetch_one(&mut other)
        .await
        .unwrap()
        .get(0);
    assert_eq!(counted, 2);
    store.close().await;
}
