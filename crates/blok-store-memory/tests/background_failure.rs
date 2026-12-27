//! BLOK-647: a run that fails where no caller hears of it leaves one line in the log, with its
//! workflow, step and message.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use blok_domain::{BlokError, JsonSchema, NodeContract};
use blok_engine::{
    Clock, Engine, EngineBuilder, FixedClock, Logger, NodeContext, NodeHandler, RunJournal,
    RunStatus,
};
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};

struct Broken(NodeContract);

#[async_trait]
impl NodeHandler for Broken {
    fn contract(&self) -> &NodeContract {
        &self.0
    }
    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        if input["ok"] == true {
            return Ok(json!({}));
        }
        Err(BlokError::business(
            "no_stock",
            "Nothing left of 7.",
            "shop/ship@1",
        ))
    }
}

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);

impl Logger for Lines {
    fn info(&self, _message: &str) {}
    fn error(&self, message: &str) {
        self.0.lock().unwrap().push(message.to_owned());
    }
}

fn ship() -> Arc<dyn NodeHandler> {
    let object = |fields| JsonSchema::object(fields, vec![]);
    let input = JsonSchema::object(
        BTreeMap::from([("ok".to_owned(), JsonSchema::any())]),
        vec!["ok".to_owned()],
    );
    let mut contract = NodeContract::new("shop/ship@1", input, object(BTreeMap::new()));
    contract.effects = vec!["mail".to_owned()];
    contract.errors = vec!["no_stock".to_owned()];
    Arc::new(Broken(contract))
}

/// Runs the one that is due, which must fail for good: its id.
async fn one_failed(engine: &Engine, journal: &MemoryStore) -> String {
    let ran = engine.process_claimed(10).await.unwrap();
    let (run_id, _) = ran.first().unwrap();
    let run = journal.get_run(run_id).await.unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Failed, "{run:?}");
    run_id.clone()
}

#[tokio::test]
async fn a_run_nobody_waits_for_says_why_it_failed() {
    let journal = Arc::new(MemoryStore::new());
    let clock = Arc::new(FixedClock::new(1_000));
    let lines = Arc::new(Lines::default());
    let workflow = |value: Value| serde_json::from_value(value).unwrap();
    let (engine, _) = EngineBuilder::new()
        .node(ship())
        .workflow(
            "workflows/order@1",
            workflow(json!({ "name": "Order", "steps": [
                { "name": "later", "node": "run/start@1", "inputs": {
                    "workflow": "workflows/ship@1", "wait": false, "input": { "ok": "${request.body.ok}" } } }
            ] })),
        )
        .workflow(
            "workflows/careless@1",
            workflow(json!({ "name": "Careless", "steps": [
                { "name": "later", "node": "run/start@1", "inputs": {
                    "workflow": "workflows/ship@1", "wait": false, "input": {} } }
            ] })),
        )
        .workflow(
            "workflows/ship@1",
            workflow(json!({ "name": "Ship", "steps": [
                { "name": "send", "node": "shop/ship@1", "inputs": { "ok": "${request.body.ok}" } }
            ] })),
        )
        .clock(Arc::clone(&clock) as Arc<dyn Clock>)
        .journal(Arc::clone(&journal) as Arc<dyn RunJournal>)
        .logger(Arc::clone(&lines) as Arc<dyn Logger>)
        .build()
        .unwrap();

    engine
        .call("workflows/order@1", json!({ "body": { "ok": true } }))
        .await
        .unwrap();
    assert_eq!(engine.process_claimed(10).await.unwrap().len(), 1);
    assert_eq!(*lines.0.lock().unwrap(), Vec::<String>::new());

    engine
        .call("workflows/order@1", json!({ "body": { "ok": false } }))
        .await
        .unwrap();
    let run_id = one_failed(&engine, &journal).await;
    let line = format!(
        "workflows/ship@1 failed with \"no_stock\" at step \"send\" (shop/ship@1): \
         Nothing left of 7. (run {run_id}, in the background)"
    );
    assert_eq!(*lines.0.lock().unwrap(), [line]);

    // A child whose request lacks what it reads fails too, once, and is not tried without end.
    lines.0.lock().unwrap().clear();
    engine
        .call("workflows/careless@1", json!({ "body": {} }))
        .await
        .unwrap();
    let run_id = one_failed(&engine, &journal).await;
    let line = format!(
        "workflows/ship@1 failed with \"invalid_input\" at workflows/ship@1: \
         The request is missing: body.ok. (run {run_id}, in the background)"
    );
    assert_eq!(*lines.0.lock().unwrap(), [line]);
    clock.set_ms(10_000_000);
    assert_eq!(engine.process_claimed(10).await.unwrap(), []);
}
