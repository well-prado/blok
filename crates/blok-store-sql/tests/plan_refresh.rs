//! A plan an engine keeps starting runs with is never old to retention (ADR 0029): the engine
//! writes it again once a day, and the write renews its `created_at_ms`. Also: a durable run is
//! journaled whether or not the engine keeps traces.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, JsonSchema, NodeContract, Workflow};
use blok_engine::{
    CallOptions, Clock, Engine, EngineBuilder, FixedClock, NodeContext, NodeHandler, RunJournal,
    SqlGateway, SqlStatement,
};
use blok_store_sql::SqlStore;
use serde_json::{Value, json};

const DAY: u64 = 86_400_000;

struct Send(NodeContract);

#[async_trait]
impl NodeHandler for Send {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, _input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        Ok(json!({}))
    }
}

/// A monthly job: one step that sends an email, so every run is journaled with its plan.
fn engine(store: &Arc<SqlStore>, clock: &Arc<FixedClock>) -> Engine {
    let mut contract = NodeContract::new(
        "t/send@1",
        JsonSchema::object(BTreeMap::new(), vec![]),
        JsonSchema::object(BTreeMap::new(), vec![]).closed(),
    );
    contract.effects = vec!["email".to_owned()];
    let steps = json!([{ "name": "send", "node": "t/send@1", "inputs": {} }]);
    let wf: Workflow =
        serde_json::from_value(json!({ "name": "cron", "version": "1.0.0", "steps": steps }))
            .unwrap();
    EngineBuilder::new()
        .journal(Arc::clone(store) as Arc<dyn RunJournal>)
        .clock(Arc::clone(clock) as Arc<dyn Clock>)
        .node(Arc::new(Send(contract)))
        .workflow("workflows/cron@1", wf)
        .build()
        .map_err(|p| p.join("; "))
        .unwrap()
        .0
}

async fn exec(store: &SqlStore, sql: &str, params: &[Value]) -> Value {
    let st = SqlStatement {
        sql: sql.to_owned(),
        params: params.to_vec(),
        expect: None,
    };
    let out = store.run(&[st]).await.unwrap();
    Value::Array(out[0].rows.iter().cloned().map(Value::Object).collect())
}

async fn call(engine: &Engine, run_id: &str) {
    let opts = CallOptions {
        run_id: Some(run_id.to_owned()),
        ..CallOptions::default()
    };
    engine
        .call_with_options("workflows/cron@1", json!({}), opts)
        .await
        .unwrap();
}

async fn created_at(store: &SqlStore, hash: &str) -> u64 {
    let sql = "SELECT created_at_ms AS at FROM blok_workflow_plans WHERE plan_hash = $1";
    exec(store, sql, &[json!(hash)]).await[0]["at"]
        .as_u64()
        .unwrap()
}

/// Forty days go by for every run: each is finished and old, so retention deletes it.
async fn age_runs(store: &SqlStore, old: u64) {
    exec(
        store,
        "UPDATE blok_runs SET updated_at_ms = $1",
        &[json!(old)],
    )
    .await;
}

async fn a_plan_in_use_survives_retention(store: Arc<SqlStore>) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let now = u64::try_from(now).unwrap();
    let clock = Arc::new(FixedClock::new(now));
    let engine = engine(&store, &clock);
    call(&engine, "r1").await;
    let sql = "SELECT plan_hash AS hash FROM blok_runs WHERE run_id = 'r1'";
    let hash = exec(&store, sql, &[]).await[0]["hash"]
        .as_str()
        .unwrap()
        .to_owned();

    // The plan was stored 40 days ago, and a deploy has since stored a newer plan of the workflow
    // that this replica does not run yet.
    let old = now - 40 * DAY;
    let sql = "UPDATE blok_workflow_plans SET created_at_ms = $1 WHERE plan_hash = $2";
    exec(&store, sql, &[json!(old), json!(hash)]).await;
    let sql = "INSERT INTO blok_workflow_plans (plan_hash, workflow_id, ir_json, created_at_ms)
               VALUES ('newer', 'workflows/cron@1', '{}', $1)";
    exec(&store, sql, &[json!(old + 1)]).await;
    age_runs(&store, old).await;

    // Within a day of its last write the engine does not write the plan again...
    clock.set_ms(now + DAY - 1);
    call(&engine, "r2").await;
    assert_eq!(created_at(&store, &hash).await, old);

    // ...a day later it does, and the write renews the plan's age.
    clock.set_ms(now + DAY);
    call(&engine, "r3").await;
    assert!(created_at(&store, &hash).await >= now);

    // No run references the plan any more, a newer one exists, and yet a pass keeps it: the
    // replaced plan nobody runs goes instead.
    age_runs(&store, old).await;
    let report = store.retention_pass(now - 30 * DAY, now).await.unwrap();
    assert_eq!((report.runs, report.plans), (3, 1));
    let sql = "SELECT plan_hash AS hash FROM blok_workflow_plans ORDER BY plan_hash";
    assert_eq!(exec(&store, sql, &[]).await, json!([{ "hash": hash }]));
}

#[tokio::test]
async fn sqlite_a_plan_in_use_survives_retention() {
    let store = SqlStore::in_memory_sqlite().await.unwrap();
    a_plan_in_use_survives_retention(Arc::new(store)).await;
}

#[tokio::test]
async fn postgres_a_plan_in_use_survives_retention_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let admin = SqlStore::connect(&dsn).await.unwrap();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let schema = format!("blok_plan_{nanos}");
    exec(&admin, &format!("CREATE SCHEMA {schema}"), &[]).await;
    let sep = if dsn.contains('?') { '&' } else { '?' };
    let url = format!("{dsn}{sep}options=-c%20search_path%3D{schema}");
    let store = SqlStore::connect(&url).await.unwrap();
    a_plan_in_use_survives_retention(Arc::new(store)).await;
    exec(&admin, &format!("DROP SCHEMA {schema} CASCADE"), &[]).await;
}

/// With no trace store, a durable run whose caller gave it no id (an HTTP request without an
/// `Idempotency-Key`) is journaled, as it is with one: a crash does not lose it.
#[tokio::test]
async fn a_durable_run_without_an_id_is_journaled_without_a_trace_store() {
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let engine = engine(&store, &Arc::new(FixedClock::new(1_000)));
    engine.call("workflows/cron@1", json!({})).await.unwrap();
    let sql = "SELECT workflow_id, status FROM blok_runs";
    let runs = json!([{ "workflow_id": "workflows/cron@1", "status": "completed" }]);
    assert_eq!(exec(&store, sql, &[]).await, runs);
}
