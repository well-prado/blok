//! BLOK-750 (ADR 0083): `neverStore` under every fault, what the journal holds meanwhile, and what is
//! refused before a run starts.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use async_trait::async_trait;
use blok_domain::never_store::{NEVER_STORED, is_never_stored};
use blok_domain::{BlokError, ErrorCategory, JsonSchema, NodeContract, Workflow};
use blok_engine::testkit::{FaultKit, FaultReport, run_with_faults};
use blok_engine::{
    CallOptions, Engine, EngineBuilder, FixedClock, NodeContext, NodeHandler, RunJournal, RunStatus,
};
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};

const MARK: &str = "content nobody may store";

/// Returns what it is given and the mark; `keep/fail@1` fails with it.
struct Content(NodeContract);

#[async_trait]
impl NodeHandler for Content {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        if self.0.id == "keep/fail@1" {
            let refused = ctx.fail("refused", format!("no to {MARK}"));
            return Err(refused.with_details(json!({ "text": MARK })));
        }
        Ok(json!({ "text": MARK, "was": input }))
    }
}

fn node(id: &str, effects: &[&str]) -> Arc<dyn NodeHandler> {
    let mut contract = NodeContract::new(id, JsonSchema::any(), JsonSchema::any());
    contract.effects = effects.iter().map(|e| (*e).to_owned()).collect();
    contract.errors = vec!["refused".to_owned()];
    if id == "keep/act@1" {
        let text = json!({ "type": "object", "required": ["x"], "additionalProperties": false,
            "properties": { "x": { "type": "string" } } });
        contract.input = serde_json::from_value(text).unwrap();
    }
    Arc::new(Content(contract))
}

fn builder(workflows: &[(&str, Value)]) -> EngineBuilder {
    let nodes = [
        node("keep/make@1", &[]),
        node("keep/ask@1", &["network.read"]),
        node("keep/act@1", &["mail"]),
        node("keep/look@1", &["local.read"]),
        node("keep/exec@1", &["local.exec"]),
        node("keep/fail@1", &["mail"]),
    ];
    let all = nodes
        .into_iter()
        .fold(EngineBuilder::new(), EngineBuilder::node);
    workflows.iter().fold(all, |builder, (id, raw)| {
        let mut raw = raw.clone();
        raw["name"] = json!(id);
        builder.workflow(*id, serde_json::from_value::<Workflow>(raw).unwrap())
    })
}

fn act(name: &str, reads: &str) -> Value {
    json!({ "name": name, "node": "keep/act@1", "inputs": { "x": reads } })
}

fn held(mut step: Value) -> Value {
    step["neverStore"] = json!(true);
    step
}

static RUNS: AtomicU32 = AtomicU32::new(0);

async fn under_every_fault(
    id: &str,
    workflows: &[(&str, Value)],
) -> (FaultReport, Arc<MemoryStore>) {
    let store = Arc::new(MemoryStore::new());
    let journal: Arc<dyn RunJournal> = Arc::<MemoryStore>::clone(&store);
    let kit = FaultKit::new(Arc::clone(&journal), 1_000);
    let (engine, _) = builder(workflows)
        .outer_layer(kit.outer())
        .layer(kit.ledger())
        .clock(kit.clock())
        .journal(journal)
        .build()
        .unwrap();
    let input = json!({ "body": { "text": MARK }, "query": { "q": MARK } });
    // A run is told to stop by its id, process-wide: the tests beside this one have others.
    let prefix = format!("f{}", RUNS.fetch_add(1, Ordering::SeqCst));
    let report = run_with_faults(&kit, &Arc::new(engine), id, &input, &prefix).await;
    let report = report.unwrap();
    assert!(report.ok() && !report.outcomes.is_empty(), "{report:#?}");
    (report, store)
}

/// The id of the run with no fault.
fn clean(report: &FaultReport) -> String {
    let (prefix, _) = report.outcomes[0].run_id.split_once('-').unwrap();
    format!("{prefix}-clean")
}

/// Everything the journal has of the runs of `report`.
async fn journaled(store: &MemoryStore, report: &FaultReport) -> String {
    let mut text = String::new();
    for run_id in report
        .outcomes
        .iter()
        .map(|o| o.run_id.as_str())
        .chain([clean(report).as_str()])
    {
        let run = store.get_run(run_id).await.unwrap().unwrap();
        let events = store.list_events(run_id).await.unwrap();
        let undos = store.list_undos(run_id).await.unwrap();
        let steps = store.finished_steps(run_id, u64::MAX).await.unwrap();
        writeln!(text, "{run:?} {events:?} {undos:?} {steps:?}").unwrap();
    }
    text
}

fn statuses(report: &FaultReport, fault: &str) -> Vec<String> {
    let of = report.outcomes.iter().filter(|o| o.fault == fault);
    of.map(|o| o.status.clone()).collect()
}

#[tokio::test]
async fn a_workflow_that_stores_nothing_acts_at_most_once() {
    let whole = json!({ "neverStore": true, "result": "${a.text}", "steps": [
        { "name": "made", "node": "keep/make@1", "inputs": { "x": "${request.body.text}" } },
        act("a", "${made.text}"),
        { "name": "no", "node": "keep/fail@1", "catch": { "as": "refused" } },
        json!({ "name": "b", "node": "keep/act@1", "if": "${refused} != null",
            "inputs": { "x": "${refused.message}" } }),
    ] });
    let (report, store) =
        under_every_fault("workflows/whole@1", &[("workflows/whole@1", whole)]).await;
    for fault in ["crashBefore", "crashAfter", "loseLease"] {
        let mut ends = statuses(&report, fault);
        // The second step fails, so its crash after the end never comes.
        let second = ends.remove(1);
        assert!(second == "failed" || fault == "crashAfter", "{fault}");
        assert!(ends.iter().all(|s| s == "failed"), "{fault}: {ends:?}");
    }
    assert!(statuses(&report, "cancel").contains(&"cancelled".to_owned()));
    assert_eq!(report.clean_status, "completed");
    let text = journaled(&store, &report).await;
    assert!(!text.contains(MARK), "{text}");
    assert!(text.contains(NEVER_STORED) && text.contains("input_not_kept"));
    // It does not run again by hand either.
    let clean = store.get_run(&clean(&report)).await.unwrap().unwrap();
    assert!(is_never_stored(&clean.input) && is_never_stored(&clean.output.unwrap()));
}

#[tokio::test]
async fn steps_that_store_nothing_leave_the_run_as_durable_as_before() {
    let mut a = act("a", "x");
    a["undo"] = json!([held(
        json!({ "name": "undone", "node": "keep/act@1", "inputs": { "x": "plain" } })
    )]);
    let sub = json!({ "neverStore": true, "steps": [act("in", "${request.body.x}")] });
    let run = json!({ "result": { "ok": true }, "steps": [
        held(json!({ "name": "asked", "node": "keep/ask@1" })),
        a,
        held(act("b", "${asked.text}")),
        { "name": "sub", "node": "workflows/sub@1", "inputs": { "x": "${asked.text}" } },
        act("c", "plain"),
    ] });
    let all = [("workflows/run@1", run), ("workflows/sub@1", sub)];
    let (report, _) = under_every_fault("workflows/run@1", &all).await;
    for fault in ["crashBefore", "crashAfter", "loseLease"] {
        let ends = statuses(&report, fault);
        assert!(ends.iter().all(|s| s == "completed"), "{fault}: {ends:?}");
    }
    assert_eq!(report.undos, 1);
}

#[tokio::test]
async fn a_run_that_needs_a_lost_output_fails_and_undoes_what_came_before() {
    let mut first = act("first", "x");
    first["undo"] = json!([act("undone", "x")]);
    let run = json!({ "result": { "ok": true }, "steps": [
        first,
        held(act("made", "x")),
        held(json!({ "name": "shaped", "node": "keep/make@1", "inputs": { "x": "${made.text}" } })),
        act("between", "x"),
        held(act("needs", "${shaped.text}")),
        act("last", "x"),
    ] });
    let (report, store) = under_every_fault("workflows/run@1", &[("workflows/run@1", run)]).await;
    let ends = statuses(&report, "crashAfter");
    // Before `made` nothing was lost; after `needs` nothing is needed any more.
    let want = [
        "completed",
        "compensated",
        "compensated",
        "completed",
        "completed",
    ];
    assert_eq!(ends, want, "{report:#?}");
    let after_made = &report
        .outcomes
        .iter()
        .find(|o| o.fault == "crashAfter" && o.status == "compensated");
    let run = store
        .get_run(&after_made.unwrap().run_id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        run.error
            .unwrap()
            .starts_with("[output_not_kept] (engine): Step")
    );
}

fn engine(workflows: &[(&str, Value)]) -> (Engine, Arc<MemoryStore>) {
    let store = Arc::new(MemoryStore::new());
    let journal: Arc<dyn RunJournal> = Arc::<MemoryStore>::clone(&store);
    let clock = Arc::new(FixedClock::new(1_000));
    let built = builder(workflows).journal(journal).clock(clock).build();
    (built.unwrap().0, store)
}

/// The caller has the error whole; whoever stores it has its code. No later try is promised.
#[tokio::test]
async fn an_error_is_whole_for_its_caller_only() {
    let fails = |never: bool| json!({ "neverStore": never, "steps": [{ "name": "no", "node": "keep/fail@1" }] });
    let all = [
        ("workflows/kept@1", fails(false)),
        ("workflows/never@1", fails(true)),
    ];
    let (engine, store) = engine(&all);
    for (id, stored) in [("workflows/kept@1", true), ("workflows/never@1", false)] {
        let options = CallOptions {
            run_id: Some(id.to_owned()),
            ..CallOptions::default()
        };
        let err = engine
            .call_with_options(id, json!({}), options)
            .await
            .unwrap_err();
        assert!(err.message.contains(MARK), "{err:?}");
        assert_eq!(err.to_string().contains(MARK), stored);
        let run = store.get_run(id).await.unwrap().unwrap();
        assert_eq!(run.status, RunStatus::Failed);
        assert_eq!(run.error.unwrap().contains(MARK), stored);
    }
    let again = engine.resume_run("workflows/never@1").await.unwrap_err();
    assert_eq!(again.code, "input_not_kept");
}

/// `run/start@1` with a name only known as it runs; one it names itself is refused at load.
#[tokio::test]
async fn a_child_run_of_such_a_workflow_does_not_start() {
    let secret = json!({ "neverStore": true, "steps": [act("a", "x")] });
    let starts = |name: &str| json!({ "steps": [{ "name": "go", "node": "run/start@1", "inputs": { "workflow": name } }] });
    let both = |name: &str| {
        [
            ("workflows/go@1", starts(name)),
            ("workflows/secret@1", secret.clone()),
        ]
    };
    let (engine, store) = engine(&both("${request.body.name}"));
    let input = json!({ "body": { "name": "workflows/secret@1" } });
    let err = engine.call("workflows/go@1", input).await.unwrap_err();
    assert_eq!(
        (err.code.as_str(), err.category),
        ("invalid_input", ErrorCategory::Validation)
    );
    assert!(store.get_run("workflows/secret@1").await.unwrap().is_none());
    let store: Arc<dyn RunJournal> = Arc::new(MemoryStore::new());
    let refused = builder(&both("workflows/secret@1")).journal(store).build();
    let problems = refused.map(|_| ()).unwrap_err();
    assert!(
        problems[0].contains("which has \"neverStore\""),
        "{problems:?}"
    );
}

/// A workflow without either option has the plan, and so the journal, it had before they existed.
#[tokio::test]
async fn a_plan_says_nothing_of_what_a_workflow_does_not_ask_for() {
    let raw = json!({ "steps": [act("a", "x")] });
    let (engine, _) = engine(&[("workflows/plain@1", raw)]);
    let plan = engine.plan("workflows/plain@1").unwrap();
    assert!(!plan.json().contains("never") && !plan.json().contains("continuous"));
}

#[tokio::test]
async fn continuous_says_what_would_be_journaled() {
    let refused = |mut raw: Value| {
        raw["continuous"] = json!(true);
        let store: Arc<dyn RunJournal> = Arc::new(MemoryStore::new());
        let built = builder(&[("workflows/a@1", raw)]).journal(store).build();
        built
            .map(|_| ())
            .err()
            .map(|all| all.join(" "))
            .unwrap_or_default()
    };
    let ask = json!({ "name": "ask", "node": "keep/ask@1" });
    assert_eq!(refused(json!({ "steps": [ask.clone()] })), "");
    let acts = refused(json!({ "steps": [ask.clone(), act("tell", "x")] }));
    assert!(
        acts.contains("step \"tell\" runs keep/act@1, which declares the effect mail"),
        "{acts}"
    );
    // A program that only looks says so; one that runs anything may change anything.
    let local = |node: &str| refused(json!({ "steps": [{ "name": "look", "node": node }] }));
    assert_eq!(local("keep/look@1"), "");
    let exec = local("keep/exec@1");
    assert!(
        exec.contains("the effect local.exec") && exec.contains("local.read"),
        "{exec}"
    );
    let waits = refused(json!({ "steps": [ask.clone(), { "wait": { "for": "1s" } }] }));
    assert!(waits.contains("it has a wait"), "{waits}");
    let queue = json!({ "queue": { "name": "q" } });
    let queued = refused(json!({ "trigger": queue, "steps": [ask] }));
    assert!(queued.contains("a queue keeps its jobs"), "{queued}");
}

/// A route written before `neverStore` maps the errors `run/start@1` had then: one more in its
/// contract would keep the app from starting.
#[tokio::test]
async fn an_app_that_starts_child_runs_loads_as_before() {
    let route = json!({
        "trigger": { "http": { "method": "POST", "path": "/go", "auth": { "mode": "public" },
            "errors": { "invalid_input": 400, "child_failed": 502 } } },
        "steps": [{ "name": "go", "node": "run/start@1", "inputs": { "workflow": "workflows/kid@1" } }]
    });
    let kid = json!({ "steps": [act("a", "x")] });
    let _ = engine(&[("workflows/go@1", route), ("workflows/kid@1", kid)]);
    let contracts = blok_engine::system_contracts();
    let start = contracts.iter().find(|c| c.id == "run/start@1").unwrap();
    assert_eq!(
        start.errors,
        ["invalid_input", "run_key_busy", "child_failed"]
    );
}

/// A child whose answer reads a step with `neverStore` has none to hand to the run that waits, which
/// goes on without it by no `catch`.
#[tokio::test]
async fn a_child_with_no_stored_answer_fails_the_step_that_waits_for_it() {
    let kid = json!({ "steps": [held(act("a", "x"))] });
    let starts = json!({ "steps": [{ "name": "go", "node": "run/start@1", "catch": { "as": "no" },
        "inputs": { "workflow": "workflows/kid@1" } }, act("after", "x")] });
    let (engine, store) = engine(&[("workflows/go@1", starts), ("workflows/kid@1", kid)]);
    let options = CallOptions {
        run_id: Some("parent".to_owned()),
        ..CallOptions::default()
    };
    let ran = engine.call_with_options("workflows/go@1", json!({}), options);
    assert_eq!(ran.await.unwrap_err().code, "workflow_suspended");
    for _ in 0..4 {
        for run in engine.claim_runs(8).await.unwrap() {
            let _ = engine.run_claimed(run).await;
        }
    }
    let child = store.get_run("parent:go").await.unwrap().unwrap();
    assert_eq!(child.status, RunStatus::Completed);
    let parent = store.get_run("parent").await.unwrap().unwrap();
    let error = parent.error.unwrap();
    assert!(
        error.starts_with("[output_not_kept]") && error.contains("was not stored"),
        "{error}"
    );
}

/// Built in or not, asking is not acting: a `GET` a workflow writes itself, and not one it is given.
#[test]
fn continuous_takes_a_get_of_the_builtin_request() {
    let contracts = blok_engine::system_contracts();
    let native = contracts.iter().map(|c| c.id.clone()).collect();
    let contracts = contracts.into_iter().map(|c| (c.id.clone(), c)).collect();
    let refused = |method: Value| {
        let step = json!({ "name": "look", "node": "http/request@1",
            "inputs": { "url": "https://example.com", "method": method } });
        let raw = json!({ "name": "a", "continuous": true, "steps": [step] });
        let all = [("a".to_owned(), serde_json::from_value(raw).unwrap())];
        blok_engine::continuous_problems(&all, &contracts, &native).len()
    };
    assert_eq!(refused(json!("GET")), 0);
    assert_eq!(refused(json!("POST")), 1);
    assert_eq!(refused(json!("${request.query.method}")), 1);
}
