//! Claiming due rows and queueing a job for each is one `transaction` block of system nodes: a
//! `db/write@1` claim that returns the rows, then `queue/enqueue@1` with `each`. The claim and
//! the jobs commit together or not at all, and a second run claims nothing twice. On SQLite, and
//! on Postgres when `BLOK_TEST_POSTGRES_URL` is set.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use blok_domain::Workflow;
use blok_engine::{EngineBuilder, RunJournal, SqlGateway, SqlStatement};
use blok_store_sql::SqlStore;
use serde_json::{Value, json};

fn sql(text: &str, params: Vec<Value>) -> SqlStatement {
    SqlStatement {
        sql: text.to_owned(),
        params,
        expect: None,
    }
}

async fn rows(store: &SqlStore, text: &str, params: Vec<Value>) -> Vec<Value> {
    let mut done = store.run(&[sql(text, params)]).await.unwrap();
    let found = done.pop().map(|r| r.rows).unwrap_or_default();
    found.into_iter().map(Value::Object).collect()
}

/// Job ids are global in `blok_dispatch` and the Postgres test database outlives a run, so each
/// id carries the run's own queue.
fn claim_workflow(queue: &str, then_fail: bool) -> Workflow {
    let mut steps = vec![
        json!({ "name": "due", "node": "db/write@1", "inputs": { "query": "subs/claim", "params": { "now": 100 } } }),
        json!({ "name": "jobs", "node": "queue/enqueue@1", "each": "${due.rows}",
                "inputs": { "queue": queue, "id": format!("{queue}:${{item.id}}"), "payload": { "sub": "${item.id}" } } }),
    ];
    if then_fail {
        steps.push(json!({ "fail": "nope" }));
    }
    serde_json::from_value(json!({ "name": "claim", "version": "1.0.0",
        "steps": [{ "transaction": "claim", "steps": steps }] }))
    .unwrap()
}

async fn scenario(store: Arc<SqlStore>, tag: &str) {
    let (table, queue) = (format!("subs_{tag}"), format!("charges-{tag}"));
    let create =
        format!("CREATE TABLE {table} (id TEXT PRIMARY KEY, due BIGINT NOT NULL, claimed BIGINT)");
    store.run(&[sql(&create, vec![])]).await.unwrap();
    let insert = format!("INSERT INTO {table} (id, due) VALUES ('a', 50), ('b', 90), ('c', 500)");
    store.run(&[sql(&insert, vec![])]).await.unwrap();
    let claim = format!(
        "UPDATE {table} SET claimed = :now WHERE due <= :now AND claimed IS NULL RETURNING id"
    );
    let run = |then_fail| {
        let store = Arc::clone(&store);
        let wf = claim_workflow(&queue, then_fail);
        let claim = claim.clone();
        async move {
            let (engine, _) = EngineBuilder::new()
                .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
                .sql(store as Arc<dyn SqlGateway>)
                .queries(BTreeMap::from([("subs/claim".to_owned(), claim)]))
                .workflow("workflows/claim@1", wf)
                .build()
                .unwrap();
            engine.call("workflows/claim@1", json!({})).await
        }
    };
    let jobs = || {
        rows(
            &store,
            "SELECT id, payload_json FROM blok_dispatch WHERE queue = $1 ORDER BY id",
            vec![json!(queue)],
        )
    };
    let claimed_sql = format!("SELECT id FROM {table} WHERE claimed IS NOT NULL ORDER BY id");
    let claimed = || rows(&store, &claimed_sql, vec![]);

    assert_eq!(run(true).await.unwrap_err().code, "nope");
    assert_eq!(
        (jobs().await, claimed().await),
        (vec![], vec![]),
        "rolled back together"
    );

    run(false).await.unwrap();
    let expected = vec![
        json!({ "id": format!("{queue}:a"), "payload_json": r#"{"sub":"a"}"# }),
        json!({ "id": format!("{queue}:b"), "payload_json": r#"{"sub":"b"}"# }),
    ];
    assert_eq!(jobs().await, expected);
    assert_eq!(
        claimed().await,
        vec![json!({ "id": "a" }), json!({ "id": "b" })]
    );
    run(false).await.unwrap();
    assert_eq!(jobs().await.len(), 2, "a second run claims nothing twice");
}

fn tag(db: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    format!("{db}{}", nanos.as_nanos() % 1_000_000_000)
}

#[tokio::test]
async fn claim_and_enqueue_commit_together_on_sqlite() {
    scenario(
        Arc::new(SqlStore::in_memory_sqlite().await.unwrap()),
        &tag("sq"),
    )
    .await;
}

#[tokio::test]
async fn claim_and_enqueue_commit_together_on_postgres() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    scenario(Arc::new(SqlStore::connect(&dsn).await.unwrap()), &tag("pg")).await;
}
