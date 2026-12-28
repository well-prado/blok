//! CLOUD-37: the fault kit (`blok_engine::testkit`) on a memory store. A saga with three steps
//! with effects and undos keeps every promise under every fault; a journal that forgets steps is
//! caught (a step ran twice).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use blok_domain::{BlokError, JsonSchema, NodeContract};
use blok_engine::testkit::{FaultKit, FaultStage, run_with_faults, run_with_faults_on};
use blok_engine::{
    CallOptions, Clock, Engine, EngineBuilder, Fence, FixedClock, NodeContext, NodeHandler,
    RunEvent, RunJournal, RunLease, RunRecord, RunStatus, UndoEntry,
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

fn saga(journal: Arc<dyn RunJournal>, kit: &FaultKit) -> Arc<Engine> {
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
    let (engine, _) = builder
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
        .unwrap();
    Arc::new(engine)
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
    // 6 plans per step, then one per undo.
    assert_eq!(report.outcomes.len(), 20);
    let broken: Vec<_> = report
        .outcomes
        .iter()
        .filter(|o| !o.problems.is_empty())
        .collect();
    assert!(broken.is_empty(), "{broken:#?}");
    // Each says its fault and the step it met.
    let said = |o: &blok_engine::testkit::FaultOutcome| (o.fault.clone(), o.step.clone());
    let met: Vec<_> = report.outcomes.iter().map(said).collect();
    assert!(met.iter().all(|(_, step)| step.is_some()), "{met:?}");
    let first = report.outcomes[0].step.clone();
    assert_eq!(met[1], ("crashAfter".to_owned(), first), "{met:?}");
    assert_ne!(met[0].1, met[6].1, "{met:?}");
    assert_eq!(met[19].0, "undoTwice", "{met:?}");
    assert!(met[19].1.as_ref().unwrap().contains("undo"), "{met:?}");
    let statuses: Vec<&str> = report.outcomes.iter().map(|o| o.status.as_str()).collect();
    assert!(statuses.contains(&"compensated"), "{statuses:?}");
    assert!(statuses.contains(&"completed"), "{statuses:?}");
    let stopped = statuses.iter().filter(|s| **s == "cancelled").count();
    assert_eq!(stopped, 3, "{statuses:?}");
}

/// BLOK-488: the runs a workflow starts and waits for run too, are faulted with it, and end. One it
/// does not wait for has a fault test of its own (BLOK-743).
#[tokio::test]
async fn a_workflow_that_starts_another_is_proven_with_it() {
    let journal: Arc<dyn RunJournal> = Arc::new(MemoryStore::new());
    let kit = FaultKit::new(Arc::clone(&journal), 1_000);
    let workflow = |value: Value| serde_json::from_value(value).unwrap();
    let engine = |wait: bool, child_waits: bool| {
        let mut child = json!([
            { "name": "hold", "node": "saga/hold@1",
                "undo": [{ "name": "free", "node": "saga/free@1" }] },
            { "name": "ship", "node": "saga/ship@1" }
        ]);
        if child_waits {
            let signal = json!({ "name": "signed", "wait": { "event": "signed" } });
            child.as_array_mut().unwrap().push(signal);
        }
        ["hold", "free", "ship", "note"]
            .iter()
            .fold(EngineBuilder::new(), |builder, name| {
                builder.node(effect(&format!("saga/{name}@1")))
            })
            .workflow(
                "workflows/parent@1",
                workflow(json!({ "name": "Parent", "steps": [
                    { "name": "start", "node": "run/start@1",
                        "inputs": { "workflow": "workflows/child@1", "wait": wait } },
                    { "name": "note", "node": "saga/note@1" }
                ] })),
            )
            .workflow(
                "workflows/child@1",
                workflow(json!({ "name": "Child", "steps": child })),
            )
            .outer_layer(kit.outer())
            .layer(kit.ledger())
            .clock(kit.clock())
            .journal(Arc::clone(&journal))
            .build()
            .unwrap()
            .0
    };
    for (wait, child_waits, clean) in [
        (true, false, "completed"),
        (false, false, "completed"),
        (true, true, "waiting"),
    ] {
        let prefix = format!("run-{wait}-{child_waits}");
        let engine = Arc::new(engine(wait, child_waits));
        let report = run_with_faults(&kit, &engine, "workflows/parent@1", &json!({}), &prefix)
            .await
            .unwrap();
        assert_eq!(report.clean_status, clean, "{report:#?}");
        // The start, the child's two steps and, once the child ended, the note.
        let steps = match (wait, child_waits) {
            (false, _) => 2,
            (true, true) => 3,
            (true, false) => 4,
        };
        assert_eq!(report.steps, steps, "{report:#?}");
        let not_followed: &[&str] = if wait { &[] } else { &["workflows/child@1"] };
        assert_eq!(report.not_followed, not_followed);
        assert!(report.ok(), "{report:#?}");
    }
}

/// Says which run it is in.
struct Me(NodeContract);

#[async_trait]
impl NodeHandler for Me {
    fn contract(&self) -> &NodeContract {
        &self.0
    }
    async fn run(&self, _input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        Ok(json!({ "id": ctx.run_id }))
    }
}

/// BLOK-743: a run started and not waited for that never ends takes no plan and none of the
/// resumes, and one that sends what the run under test waits for still runs.
#[tokio::test]
async fn a_run_nobody_waits_for_neither_holds_the_test_nor_is_forgotten() {
    let me = json!({ "name": "me", "node": "saga/me@1" });
    let start = json!({ "name": "start", "node": "run/start@1", "inputs": {
        "workflow": "workflows/child@1", "wait": false, "input": { "parent": "${me.id}" } } });
    let told = json!({ "name": "told", "wait": { "event": "told", "timeout": "1h" } });
    let rounds = (0..250).map(|n| json!({ "name": format!("round{n}"), "wait": { "for": "1m" } }));
    let tells = json!([{ "name": "tell", "node": "run/signal@1", "inputs": {
        "run": "${request.body.parent}", "name": "told" } }]);
    for (name, steps, child) in [
        ("rounds", json!([me, start]), rounds.collect()),
        ("tells", json!([me, start, told]), tells),
    ] {
        let journal: Arc<dyn RunJournal> = Arc::new(MemoryStore::new());
        let kit = FaultKit::new(Arc::clone(&journal), 1_000);
        let id = JsonSchema::object(
            BTreeMap::from([("id".to_owned(), JsonSchema::kind("string"))]),
            vec!["id".to_owned()],
        );
        let input = JsonSchema::object(BTreeMap::new(), vec![]);
        let workflow = |steps: Value| {
            serde_json::from_value(json!({ "name": "Starts", "result": {}, "steps": steps }))
                .unwrap()
        };
        let engine = EngineBuilder::new()
            .node(Arc::new(Me(NodeContract::new("saga/me@1", input, id))))
            .workflow("workflows/parent@1", workflow(steps))
            .workflow("workflows/child@1", workflow(child))
            .outer_layer(kit.outer())
            .layer(kit.ledger())
            .clock(kit.clock())
            .journal(Arc::clone(&journal))
            .build()
            .unwrap()
            .0;
        let report = run_with_faults(
            &kit,
            &Arc::new(engine),
            "workflows/parent@1",
            &json!({}),
            name,
        )
        .await
        .unwrap();
        assert_eq!((report.steps, report.outcomes.len()), (1, 6), "{report:#?}");
        assert_eq!(report.clean_status, "completed", "{report:#?}");
        assert!(report.ok(), "{report:#?}");
        assert_eq!(report.not_followed, ["workflows/child@1"]);
    }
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
    async fn release_run(
        &self,
        fence: &Fence,
        error: &str,
        at: u64,
        not_before: Option<u64>,
    ) -> Result<(), BlokError> {
        self.0.release_run(fence, error, at, not_before).await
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

/// Never returns: its process died (out of memory, killed).
struct Fatal(NodeContract);

#[async_trait]
impl NodeHandler for Fatal {
    fn contract(&self) -> &NodeContract {
        &self.0
    }
    async fn run(&self, _: Value, _: &NodeContext) -> Result<Value, BlokError> {
        std::future::pending().await
    }
}

/// Starts a run of `hold` (with an undo) then `fatal`, and claims it again after each death
/// until it ends: how many attempts died, and how the run ended.
async fn deaths_until_the_end(fatal_changes_state: bool) -> (u32, RunRecord) {
    let store = Arc::new(MemoryStore::new());
    let journal: Arc<dyn RunJournal> = Arc::clone(&store) as _;
    let clock = Arc::new(FixedClock::new(1_000));
    let open = || JsonSchema::object(BTreeMap::new(), vec![]);
    let mut contract = NodeContract::new("pdf/render@1", open(), open());
    if fatal_changes_state {
        contract.effects = vec!["files".to_owned()];
    }
    let workflow = serde_json::from_value(json!({ "name": "Render", "steps": [
        { "name": "hold", "node": "saga/hold@1",
          "undo": [{ "name": "undo-hold", "node": "saga/undo-hold@1" }] },
        { "name": "render", "node": "pdf/render@1" }
    ] }))
    .unwrap();
    let (engine, _) = EngineBuilder::new()
        .node(effect("saga/hold@1"))
        .node(effect("saga/undo-hold@1"))
        .node(Arc::new(Fatal(contract)))
        .workflow("workflows/render@1", workflow)
        .clock(Arc::clone(&clock) as Arc<dyn Clock>)
        .journal(Arc::clone(&journal))
        .build()
        .unwrap();
    let options = CallOptions {
        run_id: Some("r1".to_owned()),
        ..CallOptions::default()
    };
    let dies = Duration::from_millis(20);
    let first = engine.call_with_options("workflows/render@1", json!({}), options);
    assert!(tokio::time::timeout(dies, first).await.is_err());
    let mut deaths = 1;
    while deaths < 50 {
        clock.advance_ms(3_600_000);
        match tokio::time::timeout(dies, engine.process_claimed(1)).await {
            Err(_) => deaths += 1,
            Ok(ended) => {
                assert_eq!(ended.unwrap().len(), 1);
                break;
            }
        }
    }
    clock.advance_ms(3_600_000);
    assert!(engine.claim_runs(1).await.unwrap().is_empty(), "it is over");
    (deaths, journal.get_run("r1").await.unwrap().unwrap())
}

/// BLOK-250: a run whose step kills the process was claimed again every ten minutes, forever.
#[tokio::test]
async fn a_run_that_kills_every_process_undoes_what_it_did_and_ends() {
    let (deaths, run) = deaths_until_the_end(true).await;
    assert_eq!((deaths, run.status), (10, RunStatus::Compensated));
    assert!(run.error.unwrap().contains("run_never_ended"));
    // A step with no effects runs again while undoing, and dies again: the run is left to a person.
    let (deaths, run) = deaths_until_the_end(false).await;
    assert_eq!((deaths, run.status), (13, RunStatus::Stuck));
}

/// Writes a row once: the next run on the same database finds it there.
struct Once(NodeContract, AtomicBool);

#[async_trait]
impl NodeHandler for Once {
    fn contract(&self) -> &NodeContract {
        &self.0
    }
    async fn run(&self, _input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        if self.1.swap(true, Ordering::SeqCst) {
            return Err(BlokError::business(
                "taken",
                "It is there already.",
                "saga/once@1",
            ));
        }
        Ok(json!({}))
    }
}

/// BLOK-652: a run that failed says with which error, and a stage that gives each run an engine
/// of its own keeps them apart.
#[tokio::test]
async fn a_plan_says_the_error_its_run_ended_with() {
    struct Fresh(Arc<dyn RunJournal>, FaultKit);
    #[async_trait]
    impl FaultStage for Fresh {
        async fn next(&self) -> Result<Arc<Engine>, BlokError> {
            Ok(once(&self.0, &self.1))
        }
    }
    fn once(journal: &Arc<dyn RunJournal>, kit: &FaultKit) -> Arc<Engine> {
        let object = || JsonSchema::object(BTreeMap::new(), vec![]);
        let mut contract = NodeContract::new("saga/once@1", object(), object());
        contract.effects = vec!["db".to_owned()];
        contract.errors = vec!["taken".to_owned()];
        let steps = json!({ "name": "Once", "steps": [{ "name": "put", "node": "saga/once@1" }] });
        let (engine, _) = EngineBuilder::new()
            .node(Arc::new(Once(contract, AtomicBool::new(false))))
            .workflow("workflows/once@1", serde_json::from_value(steps).unwrap())
            .outer_layer(kit.outer())
            .layer(kit.ledger())
            .clock(kit.clock())
            .journal(Arc::clone(journal))
            .build()
            .unwrap();
        Arc::new(engine)
    }
    let journal: Arc<dyn RunJournal> = Arc::new(MemoryStore::new());
    let kit = FaultKit::new(Arc::clone(&journal), 1_000);
    let (id, input) = ("workflows/once@1", json!({}));
    let report = run_with_faults(&kit, &once(&journal, &kit), id, &input, "same")
        .await
        .unwrap();
    let said = &report.outcomes[0].problems;
    assert!(
        said[0].contains("it ended failed with the error")
            && said[0].contains("It is there already."),
        "{said:?}"
    );
    let fresh = Fresh(Arc::clone(&journal), kit.clone());
    let report = run_with_faults_on(&kit, &fresh, id, &input, "fresh")
        .await
        .unwrap();
    assert!(report.ok(), "{report:#?}");
}
