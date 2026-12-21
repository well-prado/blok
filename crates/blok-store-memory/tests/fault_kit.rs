//! CLOUD-37: the fault kit (`blok_engine::testkit`) on a memory store. A saga with three steps
//! with effects and undos keeps every promise under every fault; a journal that forgets steps is
//! caught (a step ran twice).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, JsonSchema, NodeContract};
use blok_engine::testkit::{FaultKit, run_with_faults};
use blok_engine::{
    EngineBuilder, Fence, NodeContext, NodeHandler, RunEvent, RunJournal, RunLease, RunRecord,
    RunStatus, UndoEntry,
};
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};

struct Effect(NodeContract);

#[async_trait]
impl NodeHandler for Effect {
    fn contract(&self) -> &NodeContract {
        &self.0
    }
    async fn run(&self, _input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        Ok(json!({ "step": ctx.step_key }))
    }
}

fn effect(id: &str) -> Arc<dyn NodeHandler> {
    let output = JsonSchema::object(
        BTreeMap::from([("step".to_owned(), JsonSchema::any())]),
        vec![],
    );
    let mut contract = NodeContract::new(id, JsonSchema::object(BTreeMap::new(), vec![]), output);
    contract.effects = vec!["payment".to_owned()];
    Arc::new(Effect(contract))
}

fn saga(journal: Arc<dyn RunJournal>, kit: &FaultKit) -> blok_engine::Engine {
    let step = |name: &str| {
        json!({ "name": name, "node": format!("saga/{name}@1"),
            "undo": [{ "name": format!("undo-{name}"), "node": format!("saga/undo-{name}@1") }] })
    };
    let mut builder = EngineBuilder::new();
    for name in ["hold", "charge", "ship"] {
        builder = builder
            .node(effect(&format!("saga/{name}@1")))
            .node(effect(&format!("saga/undo-{name}@1")));
    }
    builder
        .workflow(
            "workflows/saga@1",
            serde_json::from_value(json!({ "name": "Saga", "result": "${ship}", "steps": [
                step("hold"), step("charge"), step("ship")
            ] }))
            .unwrap(),
        )
        .outer_layer(kit.outer())
        .layer(kit.ledger())
        .clock(kit.clock())
        .journal(journal)
        .build()
        .unwrap()
        .0
}

#[tokio::test]
async fn a_saga_keeps_its_promises_under_every_fault() {
    let journal: Arc<dyn RunJournal> = Arc::new(MemoryStore::new());
    let kit = FaultKit::new(Arc::clone(&journal), 1_000);
    let engine = saga(Arc::clone(&journal), &kit);
    let report = run_with_faults(&kit, &engine, "workflows/saga@1", &json!({}), "saga")
        .await
        .unwrap();
    assert_eq!((report.steps, report.undos), (3, 2), "{report:#?}");
    // 5 plans per step, then one per undo.
    assert_eq!(report.outcomes.len(), 17);
    let broken: Vec<_> = report
        .outcomes
        .iter()
        .filter(|o| !o.problems.is_empty())
        .collect();
    assert!(broken.is_empty(), "{broken:#?}");
    let statuses: Vec<&str> = report.outcomes.iter().map(|o| o.status.as_str()).collect();
    assert!(statuses.contains(&"compensated"), "{statuses:?}");
    assert!(statuses.contains(&"completed"), "{statuses:?}");
}

/// A journal that never finds a stored step: every replay runs the steps again.
struct Forgetful(Arc<MemoryStore>);

#[async_trait]
impl RunJournal for Forgetful {
    async fn start_run(&self, record: &RunRecord) -> Result<RunLease, BlokError> {
        self.0.start_run(record).await
    }
    async fn get_run(&self, run_id: &str) -> Result<Option<RunRecord>, BlokError> {
        self.0.get_run(run_id).await
    }
    async fn complete_run(
        &self,
        fence: &Fence,
        status: RunStatus,
        output: Option<&Value>,
        error: Option<&str>,
        at: u64,
    ) -> Result<(), BlokError> {
        self.0.complete_run(fence, status, output, error, at).await
    }
    async fn get_step(&self, _run_id: &str, _step_key: &str) -> Result<Option<Value>, BlokError> {
        Ok(None)
    }
    async fn save_step(&self, fence: &Fence, key: &str, output: &Value) -> Result<(), BlokError> {
        self.0.save_step(fence, key, output).await
    }
    async fn record_undo(&self, fence: &Fence, key: &str, out: &Value) -> Result<(), BlokError> {
        self.0.record_undo(fence, key, out).await
    }
    async fn list_undos(&self, run_id: &str) -> Result<Vec<UndoEntry>, BlokError> {
        self.0.list_undos(run_id).await
    }
    async fn schedule_wakeup(
        &self,
        fence: &Fence,
        key: &str,
        at: Option<u64>,
        now: u64,
        events: &[String],
    ) -> Result<(), BlokError> {
        self.0.schedule_wakeup(fence, key, at, now, events).await
    }
    async fn claim_runs(
        &self,
        worker: &str,
        now: u64,
        lease: u64,
        limit: u32,
    ) -> Result<Vec<RunRecord>, BlokError> {
        self.0.claim_runs(worker, now, lease, limit).await
    }
    async fn release_run(&self, fence: &Fence, error: &str, at: u64) -> Result<(), BlokError> {
        self.0.release_run(fence, error, at).await
    }
    async fn renew_lease(&self, fence: &Fence, until: u64) -> Result<bool, BlokError> {
        self.0.renew_lease(fence, until).await
    }
    async fn append_event(&self, event: &RunEvent) -> Result<(), BlokError> {
        self.0.append_event(event).await
    }
    async fn list_events(&self, run_id: &str) -> Result<Vec<RunEvent>, BlokError> {
        self.0.list_events(run_id).await
    }
    async fn begin_unwind(&self, fence: &Fence, error: &str, at: u64) -> Result<(), BlokError> {
        self.0.begin_unwind(fence, error, at).await
    }
}

#[tokio::test]
async fn the_kit_catches_a_journal_that_runs_steps_again() {
    let journal: Arc<dyn RunJournal> = Arc::new(Forgetful(Arc::new(MemoryStore::new())));
    let kit = FaultKit::new(Arc::clone(&journal), 1_000);
    let engine = saga(Arc::clone(&journal), &kit);
    let report = run_with_faults(&kit, &engine, "workflows/saga@1", &json!({}), "saga")
        .await
        .unwrap();
    assert!(!report.ok());
    let crash = report
        .outcomes
        .iter()
        .find(|o| o.plan == "crash after step #2")
        .unwrap();
    assert!(
        crash.problems.iter().any(|p| p.contains("ran 2 times")),
        "{crash:#?}"
    );
}
