//! The database concurrency nodes under contention: many calls at once, each on its own pool
//! connection on Postgres, and inside `transaction` blocks. One lock holder, one first claim, an
//! exact count, a limit that never lets one more through, and rows claimed once. On SQLite, and on
//! Postgres when `BLOK_TEST_POSTGRES_URL` is set.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::sync::Arc;

use blok_domain::Workflow;
use blok_engine::{Engine, EngineBuilder, RunJournal, SqlGateway, SqlStatement};
use blok_store_sql::SqlStore;
use futures::future::join_all;
use serde_json::{Value, json};

fn engine(store: &Arc<SqlStore>) -> Arc<Engine> {
    let wf: Workflow = serde_json::from_value(json!({ "name": "guarded", "version": "1.0.0",
        "steps": [{ "transaction": "t", "steps": [
            { "name": "lock", "node": "lock/acquire@1", "inputs": { "key": "${request.body.key}", "ttlMs": 60000 } },
            { "name": "seen", "node": "once/claim@1", "inputs": { "key": "${request.body.key}" } }
        ] }],
        "result": { "acquired": "${lock.acquired}", "first": "${seen.first}" } }))
    .unwrap();
    let (engine, _) = EngineBuilder::new()
        .journal(Arc::clone(store) as Arc<dyn RunJournal>)
        .sql(Arc::clone(store) as Arc<dyn SqlGateway>)
        .workflow("workflows/guarded@1", wf)
        .build()
        .unwrap();
    Arc::new(engine)
}

/// `n` calls of `node` with `input` at once.
async fn at_once(engine: &Arc<Engine>, node: &str, input: Value, n: usize) -> Vec<Value> {
    let calls = (0..n).map(|_| {
        let (engine, node, input) = (Arc::clone(engine), node.to_owned(), input.clone());
        tokio::spawn(async move { engine.call(&node, input).await })
    });
    join_all(calls)
        .await
        .into_iter()
        .map(|r| r.unwrap().unwrap())
        .collect()
}

fn count(outs: &[Value], field: &str) -> usize {
    outs.iter().filter(|o| o[field] == json!(true)).count()
}

async fn locks_and_keys(engine: &Arc<Engine>, tag: &str) {
    let key = json!({ "key": format!("{tag}:lock") });
    let outs = at_once(engine, "lock/acquire@1", key.clone(), 16).await;
    assert_eq!(count(&outs, "acquired"), 1, "{outs:?}");
    let token = outs.iter().find(|o| o["acquired"] == json!(true)).unwrap()["token"].clone();
    let release = json!({ "key": key["key"], "token": token });
    let freed = at_once(engine, "lock/release@1", release, 4).await;
    assert_eq!(
        count(&freed, "released"),
        1,
        "only the holder releases, once"
    );
    let again = at_once(engine, "lock/acquire@1", key, 8).await;
    assert_eq!(
        count(&again, "acquired"),
        1,
        "a released lock is taken again"
    );

    let once = json!({ "key": format!("{tag}:evt") });
    let outs = at_once(engine, "once/claim@1", once, 16).await;
    assert_eq!(count(&outs, "first"), 1, "{outs:?}");

    let block = json!({ "body": { "key": format!("{tag}:block") } });
    let outs = at_once(engine, "workflows/guarded@1", block, 8).await;
    assert_eq!(count(&outs, "acquired"), 1, "{outs:?}");
    assert_eq!(count(&outs, "first"), 1, "{outs:?}");
}

async fn counts_and_limits(engine: &Arc<Engine>, tag: &str) {
    let incr = json!({ "key": format!("{tag}:n"), "windowMs": 86_400_000 });
    let outs = at_once(engine, "counter/incr@1", incr, 40).await;
    let values: BTreeSet<i64> = outs.iter().map(|o| o["value"].as_i64().unwrap()).collect();
    assert_eq!(values, (1..=40).collect(), "every increment counted once");

    for (mode, how) in [
        ("mode", json!("fixed")),
        ("mode", json!("sliding")),
        ("refill", json!(3)),
    ] {
        let mut check =
            json!({ "key": format!("{tag}:{how}"), "limit": 10, "windowMs": 3_600_000 });
        check[mode] = how;
        let outs = at_once(engine, "limit/check@1", check.clone(), 30).await;
        assert_eq!(count(&outs, "allowed"), 10, "{mode}: {outs:?}");
        let refused = outs.iter().find(|o| o["allowed"] == json!(false)).unwrap();
        assert_eq!(refused["remaining"], json!(0));
        assert!(refused["retryAfterMs"].as_i64().unwrap() > 0, "{refused}");
    }
}

async fn claims(store: &Arc<SqlStore>, engine: &Arc<Engine>, tag: &str) {
    let table = format!("jobs_{tag}");
    let create = format!(
        "CREATE TABLE {table} (id TEXT PRIMARY KEY, due_at BIGINT NOT NULL, lease_until BIGINT)"
    );
    let values: Vec<String> = (0..50).map(|i| format!("('j{i:02}', {i})")).collect();
    let insert = format!(
        "INSERT INTO {table} (id, due_at) VALUES {}",
        values.join(", ")
    );
    for sql in [create, insert] {
        let st = SqlStatement {
            sql,
            params: vec![],
            expect: None,
        };
        store.run(&[st]).await.unwrap();
    }
    let claim =
        json!({ "table": table, "dueColumn": "due_at", "leaseColumn": "lease_until", "limit": 7 });
    let mut seen = Vec::new();
    for _ in 0..3 {
        for out in at_once(engine, "db/claim@1", claim.clone(), 6).await {
            let rows = out["rows"].as_array().unwrap();
            assert_eq!(out["count"], json!(rows.len()));
            seen.extend(rows.iter().map(|r| r["id"].as_str().unwrap().to_owned()));
        }
    }
    let unique: BTreeSet<&String> = seen.iter().collect();
    assert_eq!(unique.len(), seen.len(), "a row claimed twice: {seen:?}");
    assert_eq!(seen.len(), 50, "every due row claimed");
}

async fn scenario(store: SqlStore, tag: &str) {
    let store = Arc::new(store);
    let engine = engine(&store);
    locks_and_keys(&engine, tag).await;
    counts_and_limits(&engine, tag).await;
    claims(&store, &engine, tag).await;
}

fn tag(db: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    format!("{db}{}", nanos.as_nanos() % 1_000_000_000)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrency_nodes_hold_under_contention_on_sqlite() {
    scenario(SqlStore::in_memory_sqlite().await.unwrap(), &tag("sq")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrency_nodes_hold_under_contention_on_sqlite_file() {
    let path = std::env::temp_dir().join(format!("blok-conc-{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let url = format!("sqlite://{}?mode=rwc", path.display());
    scenario(SqlStore::connect(&url).await.unwrap(), &tag("sf")).await;
    let _ = std::fs::remove_file(path);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrency_nodes_hold_under_contention_on_postgres() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    scenario(SqlStore::connect(&dsn).await.unwrap(), &tag("pg")).await;
}
