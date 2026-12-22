//! blok.json `budgets` (CORE-14): two replicas on one database never make more calls with a
//! connection than its budget, retries included; the call over it is not made, and a database
//! that is gone lets calls through. On SQLite, and on Postgres when `BLOK_TEST_POSTGRES_URL` is
//! set.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use blok_domain::{BlokError, ConnectionBudget, NodeContract, Workflow};
use blok_engine::{
    Engine, EngineBuilder, MemorySecretStore, NodeContext, NodeHandler, SqlGateway, SqlResult,
    SqlStatement,
};
use blok_store_sql::SqlStore;
use futures::future::join_all;
use serde_json::{Value, json};

/// A provider that counts the calls it got; a `{ "flaky": true }` one times out every time.
struct Psp {
    contract: NodeContract,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl NodeHandler for Psp {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if input["flaky"] == json!(true) {
            return Err(BlokError::timeout(&self.contract.id));
        }
        Ok(json!({}))
    }
}

fn charge(name: &str) -> Workflow {
    serde_json::from_value(json!({ "name": name, "version": "1.0.0", "steps": [
        { "name": "charge", "node": "psp/charge@1", "connect": { "psp": name },
          "inputs": { "flaky": "${request.body.flaky}" } }
    ] }))
    .unwrap()
}

/// One replica: `workflows/<prefix>@1` calls with the budgeted connection, `free` without one.
fn replica(sql: Arc<dyn SqlGateway>, prefix: &str, calls: &Arc<AtomicUsize>) -> Arc<Engine> {
    let contract = serde_json::from_value(json!({
        "id": "psp/charge@1", "description": "Charges.", "idempotent": true, "retries": 2,
        "connections": { "psp": { "provider": "psp" } },
        "input": { "type": "object", "properties": { "flaky": { "type": "boolean" } } },
        "output": { "type": "object", "additionalProperties": false }
    }))
    .unwrap();
    let mut secrets = MemorySecretStore::new();
    secrets.insert(prefix, BTreeMap::new());
    secrets.insert("free", BTreeMap::new());
    let budget = ConnectionBudget {
        limit: 5,
        per: "12h".to_owned(),
    };
    let calls = Arc::clone(calls);
    let (engine, _) = EngineBuilder::new()
        .sql(sql)
        .secrets(Arc::new(secrets))
        .node(Arc::new(Psp { contract, calls }))
        .budgets(BTreeMap::from([(prefix.to_owned(), budget)]))
        .workflow(format!("workflows/{prefix}@1"), charge(prefix))
        .workflow("workflows/free@1", charge("free"))
        .build()
        .unwrap();
    Arc::new(engine)
}

async fn calls_at_once(replicas: &[Arc<Engine>], workflow: &str, n: usize) -> Vec<BlokError> {
    let calls = replicas.iter().cycle().take(n).map(|engine| {
        let (engine, id) = (Arc::clone(engine), format!("workflows/{workflow}@1"));
        tokio::spawn(async move {
            let request = json!({ "body": { "flaky": false } });
            engine.call(&id, request).await
        })
    });
    let ended = join_all(calls).await;
    ended.into_iter().filter_map(|r| r.unwrap().err()).collect()
}

async fn holds_for_every_replica(store: &Arc<SqlStore>, tag: &str) {
    let calls = Arc::new(AtomicUsize::new(0));
    let both: Vec<_> = (0..2)
        .map(|_| replica(Arc::clone(store) as Arc<dyn SqlGateway>, tag, &calls))
        .collect();
    let refused = calls_at_once(&both, tag, 12).await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        5,
        "the provider got the budget"
    );
    assert_eq!(refused.len(), 7);
    for err in &refused {
        assert_eq!(err.code, "rate_limited");
        assert!(err.retryable, "a durable run waits and tries again");
        assert_eq!(err.http_status, Some(503));
    }
    let free = calls_at_once(&both, "free", 8).await;
    assert_eq!(free.len(), 0, "another connection has no budget");
}

async fn each_try_counts(store: &Arc<SqlStore>, tag: &str) {
    let calls = Arc::new(AtomicUsize::new(0));
    let engine = replica(Arc::clone(store) as Arc<dyn SqlGateway>, tag, &calls);
    let id = format!("workflows/{tag}@1");
    let flaky = json!({ "body": { "flaky": true } });
    let first = engine.call(&id, flaky.clone()).await.unwrap_err();
    assert_eq!(
        (first.code.as_str(), calls.load(Ordering::SeqCst)),
        ("timeout", 3)
    );
    let second = engine.call(&id, flaky).await.unwrap_err();
    assert_eq!(
        (second.code.as_str(), calls.load(Ordering::SeqCst)),
        ("rate_limited", 5),
        "the third try of the second call found the budget spent"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_budget_holds_for_every_replica_and_try() {
    let sqlite = Arc::new(SqlStore::connect("sqlite::memory:").await.unwrap());
    holds_for_every_replica(&sqlite, "psp").await;
    each_try_counts(&sqlite, "tries").await;
    if let Ok(url) = std::env::var("BLOK_TEST_POSTGRES_URL") {
        let postgres = Arc::new(SqlStore::connect(&url).await.unwrap());
        let tag = format!("psp-{}", std::process::id());
        holds_for_every_replica(&postgres, &tag).await;
        each_try_counts(&postgres, &format!("{tag}-tries")).await;
    }
}

struct Gone;

#[async_trait]
impl SqlGateway for Gone {
    async fn run(&self, _statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        Err(BlokError::unexpected("The database is gone.", "db"))
    }

    async fn read(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        self.run(statements).await
    }
}

#[tokio::test]
async fn a_database_that_is_gone_lets_calls_through() {
    let calls = Arc::new(AtomicUsize::new(0));
    let engine = replica(Arc::new(Gone), "psp", &calls);
    let refused = calls_at_once(&[engine], "psp", 8).await;
    assert_eq!((refused.len(), calls.load(Ordering::SeqCst)), (0, 8));
}

#[test]
fn a_budget_that_protects_nothing_is_a_problem() {
    let budgets: BTreeMap<String, ConnectionBudget> = serde_json::from_value(json!({
        "psp": { "limit": 5, "per": "12h" },
        "pps": { "limit": 5, "per": "12h" },
        "long": { "limit": 5, "per": "60d" }
    }))
    .unwrap();
    let workflows = [("workflows/psp@1".to_owned(), charge("psp"))];
    let found = blok_engine::budget::check_budgets(&budgets, &workflows).join("\n");
    assert!(
        found.contains("budgets.long: per is at most 31d."),
        "{found}"
    );
    assert!(found.contains("binds a connection \"pps\""), "{found}");
    assert!(!found.contains("\"psp\""), "{found}");
}
