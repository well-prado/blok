//! A queue trigger with `"fair": true` (ADR 0063): the app's own workers take turns between the
//! queue's groups under limits that change while they run, and jobs queued before the queue was
//! fair run too. On SQLite, and on Postgres when `BLOK_TEST_POSTGRES_URL` is set.
#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use blok_domain::{BlokError, NodeContract, Workflow};
use blok_engine::{
    DispatchStore, Engine, EngineBuilder, NodeContext, NodeHandler, RunJournal, SqlGateway,
    SystemClock,
};
use blok_store_sql::SqlStore;
use blok_triggers::{QueueJobOutcome, QueueWorker};
use serde_json::{Value, json};

/// `t/work@1`: notes who it worked for; `bad` jobs fail for good.
struct Work(NodeContract, Mutex<Vec<String>>);

#[async_trait]
impl NodeHandler for Work {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        let who = input["who"].as_str().unwrap().to_owned();
        self.1.lock().unwrap().push(who.clone());
        if who == "bad" {
            return Err(BlokError::business("broken", "No.", &self.0.id));
        }
        Ok(json!({}))
    }
}

fn app(store: &Arc<SqlStore>) -> (Arc<Engine>, Arc<Work>) {
    let contract = json!({ "id": "t/work@1", "input": { "type": "object" },
        "output": { "type": "object" }, "errors": ["broken"] });
    let work = Arc::new(Work(
        serde_json::from_value(contract).unwrap(),
        Mutex::default(),
    ));
    let wf: Workflow = serde_json::from_value(json!({
        "name": "work",
        "trigger": { "queue": { "name": "jobs", "fair": true } },
        "steps": [{ "name": "w", "node": "t/work@1", "inputs": { "who": "${request.body.who}" } }]
    }))
    .unwrap();
    let (engine, _) = EngineBuilder::new()
        .node(Arc::clone(&work) as Arc<dyn NodeHandler>)
        .workflow("workflows/work@1", wf)
        .sql(Arc::clone(store) as Arc<dyn SqlGateway>)
        .journal(Arc::clone(store) as Arc<dyn RunJournal>)
        .build()
        .unwrap();
    (Arc::new(engine), work)
}

#[allow(clippy::cognitive_complexity)] // one story, step by step
async fn turns_limits_and_dead_letters(store: Arc<SqlStore>, queue: &str) {
    let (engine, work) = app(&store);
    let dispatch = Arc::clone(&store) as Arc<dyn DispatchStore>;
    let clock = Arc::new(SystemClock);
    let worker = QueueWorker::new(
        Arc::clone(&engine),
        Arc::clone(&dispatch),
        clock,
        queue,
        "workflows/work@1",
        "w1",
    )
    .with_fair(true);
    let enqueue = |who: &str, n: usize, group: Option<&str>| {
        let mut job = json!({ "queue": queue, "id": format!("{queue}/{who}-{n}"),
            "payload": { "who": who } });
        if let Some(group) = group {
            job["group"] = json!(group);
        }
        let engine = Arc::clone(&engine);
        async move { engine.call("queue/enqueue@1", job).await.unwrap() }
    };
    // Queued with no group: the queue was not fair yet.
    enqueue("old", 0, None).await;
    for n in 0..6 {
        enqueue("big", n, Some("big")).await;
    }
    enqueue("small", 0, Some("small")).await;
    for _ in 0..3 {
        worker.poll_once().await.unwrap().unwrap();
    }
    let mut first = std::mem::take(&mut *work.1.lock().unwrap());
    first.sort();
    assert_eq!(first, ["big", "old", "small"], "one turn each");

    // Paused while the worker runs, then on again.
    let limit = |total: Value| {
        let ask = json!({ "queue": queue, "group": "big", "total": total });
        engine.call("queue/limit@1", ask)
    };
    limit(json!(0)).await.unwrap();
    assert!(worker.poll_once().await.unwrap().is_none());
    limit(Value::Null).await.unwrap();
    let batch = worker.claim_many(4).await.unwrap();
    assert_eq!((batch.jobs.len(), batch.more), (4, true));
    for job in batch.jobs {
        worker.run(job).await.unwrap();
    }

    // A job that fails for good goes to the dead letters, as on any `deadLetter` queue.
    enqueue("bad", 0, Some("other")).await;
    let outcomes = [
        worker.poll_once().await.unwrap().unwrap(),
        worker.poll_once().await.unwrap().unwrap(),
    ];
    let dead = outcomes
        .iter()
        .filter(|o| matches!(o, QueueJobOutcome::DeadLettered { .. }));
    assert_eq!(dead.count(), 1, "{outcomes:?}");
    assert!(worker.poll_once().await.unwrap().is_none());
    assert_eq!(
        dispatch.dead_letters(Some(queue), 9).await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn a_fair_trigger_on_sqlite() {
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    turns_limits_and_dead_letters(store, "jobs").await;
}

#[tokio::test]
async fn a_fair_trigger_on_postgres_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let store = Arc::new(SqlStore::connect(&dsn).await.unwrap());
    let queue = format!("fair-trigger-{}", std::process::id());
    turns_limits_and_dead_letters(store, &queue).await;
}
