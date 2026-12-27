//! A step's `catch` (BLOK-378): its final failure is a value, and the run goes on.
#![allow(clippy::unwrap_used)]

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, NodeContract, Workflow};
use blok_engine::{
    CODE_RUN_RETRYING, CallOptions, Clock, Engine, EngineBuilder, FixedClock, NodeContext,
    NodeHandler, RunJournal, RunStatus,
};
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};

/// Fails with each of its codes in turn, then succeeds; `down` is a passing error.
struct Send {
    contract: NodeContract,
    codes: Vec<&'static str>,
    calls: AtomicU32,
}

#[async_trait]
impl NodeHandler for Send {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, _input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) as usize;
        let Some(code) = self.codes.get(call) else {
            return Ok(json!({ "id": "m1" }));
        };
        let category = match *code {
            "down" => ErrorCategory::Dependency,
            _ => ErrorCategory::Data,
        };
        Err(BlokError::new(*code, "No.", "ext/send@1", category)
            .with_details(json!({ "status": 400 })))
    }
}

/// Keeps what it is given; the first call of one made to `break_once` fails for a passing reason.
struct Note {
    contract: NodeContract,
    seen: Mutex<Vec<Value>>,
    break_once: Mutex<bool>,
}

#[async_trait]
impl NodeHandler for Note {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        if std::mem::take(&mut *self.break_once.lock().unwrap()) {
            return Err(BlokError::new(
                "down",
                "Later.",
                "ext/note@1",
                ErrorCategory::Dependency,
            ));
        }
        self.seen.lock().unwrap().push(input);
        Ok(json!({}))
    }
}

struct World {
    engine: Engine,
    send: Arc<Send>,
    note: Arc<Note>,
    store: Arc<MemoryStore>,
    clock: Arc<FixedClock>,
}

fn contract(id: &str) -> NodeContract {
    serde_json::from_value(json!({
        "id": id, "effects": ["http"], "errors": ["refused", "down"], "retryable": ["down"],
        "input": { "type": "object" },
        "output": { "type": "object", "properties": { "id": { "type": "string" } } }
    }))
    .unwrap()
}

fn world(
    codes: &[&'static str],
    break_once: bool,
    workflows: Vec<(&str, Value)>,
) -> Result<World, Vec<String>> {
    let send = Arc::new(Send {
        contract: contract("ext/send@1"),
        codes: codes.to_vec(),
        calls: AtomicU32::new(0),
    });
    let note = Arc::new(Note {
        contract: contract("ext/note@1"),
        seen: Mutex::default(),
        break_once: Mutex::new(break_once),
    });
    let (store, clock) = (
        Arc::new(MemoryStore::new()),
        Arc::new(FixedClock::new(1_000)),
    );
    let mut builder = EngineBuilder::new()
        .node(Arc::clone(&send) as Arc<dyn NodeHandler>)
        .node(Arc::clone(&note) as Arc<dyn NodeHandler>)
        .clock(Arc::clone(&clock) as Arc<dyn Clock>)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>);
    for (id, raw) in workflows {
        let wf: Workflow = serde_json::from_value(raw).unwrap();
        builder = builder.workflow(id, wf);
    }
    let (engine, _) = builder.build()?;
    Ok(World {
        engine,
        send,
        note,
        store,
        clock,
    })
}

fn sending(catch: &Value) -> Value {
    json!({
        "name": "send", "version": "1.0.0",
        "steps": [
            { "name": "send", "node": "ext/send@1", "catch": catch,
              "onError": [{ "name": "failed", "node": "ext/note@1", "inputs": { "failed": "${error.code}" } }] },
            { "name": "told", "node": "ext/note@1", "if": "${refused} != null",
              "inputs": { "why": "${refused.code}", "status": "${refused.details.status}" } },
            { "name": "sent", "node": "ext/note@1", "if": "${refused} == null",
              "inputs": { "id": "${send.id}" } }
        ],
        "result": { "id": "${send.id}", "refused": "${refused.code}" }
    })
}

impl World {
    /// Runs `workflows/send@1` to its end, claiming it as often as it is retried.
    async fn finish(&self) -> Result<Value, BlokError> {
        let opts = CallOptions {
            run_id: Some("r1".to_owned()),
            ..CallOptions::default()
        };
        let mut out = self
            .engine
            .call_with_options("workflows/send@1", json!({}), opts)
            .await;
        while out.as_ref().is_err_and(|err| err.code == CODE_RUN_RETRYING) {
            self.clock.advance_ms(600_000);
            out = self.engine.process_claimed(1).await?.remove(0).1;
        }
        out
    }

    fn seen(&self) -> Vec<Value> {
        self.note.seen.lock().unwrap().clone()
    }

    fn sends(&self) -> u32 {
        self.send.calls.load(Ordering::SeqCst)
    }
}

#[tokio::test]
async fn a_caught_failure_is_read_and_the_run_completes() {
    let w = world(
        &["refused"],
        false,
        vec![("workflows/send@1", sending(&json!({ "as": "refused" })))],
    )
    .unwrap();
    assert_eq!(w.finish().await.unwrap(), json!({ "refused": "refused" }));
    assert_eq!(
        w.seen(),
        [
            json!({ "failed": "refused" }),
            json!({ "why": "refused", "status": 400 })
        ]
    );
    let run = w.store.get_run("r1").await.unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Completed);
}

#[tokio::test]
async fn a_step_that_works_has_no_error() {
    let w = world(
        &[],
        false,
        vec![("workflows/send@1", sending(&json!({ "as": "refused" })))],
    )
    .unwrap();
    assert_eq!(w.finish().await.unwrap(), json!({ "id": "m1" }));
    assert_eq!(w.seen(), [json!({ "id": "m1" })]);
}

/// A passing error is retried first, and only the codes named are taken.
#[tokio::test]
async fn retries_come_first_and_other_codes_fail_the_run() {
    let catch = json!({ "as": "refused", "codes": ["refused"] });
    let w = world(
        &["down", "refused"],
        false,
        vec![("workflows/send@1", sending(&catch))],
    )
    .unwrap();
    assert_eq!(w.finish().await.unwrap(), json!({ "refused": "refused" }));
    assert_eq!(w.sends(), 2);

    let w = world(
        &["down"; 9],
        false,
        vec![("workflows/send@1", sending(&catch))],
    )
    .unwrap();
    assert_eq!(w.finish().await.unwrap_err().code, "down");
    assert_eq!(
        (w.sends(), w.seen()),
        (5, vec![json!({ "failed": "down" })])
    );
}

/// A run stopped after the failure was taken goes on from there: the step, which would work now,
/// is not tried again.
#[tokio::test]
async fn a_failure_taken_stays_taken_when_the_run_is_retried() {
    let w = world(
        &["refused"],
        true,
        vec![("workflows/send@1", sending(&json!({ "as": "refused" })))],
    )
    .unwrap();
    assert_eq!(w.finish().await.unwrap(), json!({ "refused": "refused" }));
    assert_eq!(w.sends(), 1);
    assert_eq!(w.seen().len(), 2);
}

/// In a workflow another one runs, too: a passing error there waits for the run's retries, and its
/// `onError` runs once.
#[tokio::test]
async fn a_step_of_a_workflow_called_by_another_retries_before_it_is_taken() {
    let parent = json!({ "name": "parent", "version": "1.0.0",
        "steps": [{ "name": "inner", "node": "workflows/inner@1" }], "result": "${inner}" });
    let w = world(
        &["down"; 9],
        false,
        vec![
            ("workflows/send@1", parent),
            ("workflows/inner@1", sending(&json!({ "as": "refused" }))),
        ],
    )
    .unwrap();
    assert_eq!(w.finish().await.unwrap(), json!({ "refused": "down" }));
    assert_eq!(w.sends(), 5);
    assert_eq!(
        w.seen(),
        [
            json!({ "failed": "down" }),
            json!({ "why": "down", "status": 400 })
        ]
    );
}

#[test]
fn the_check_knows_what_may_not_be_there() {
    let problems = |raw: Value| {
        world(&[], false, vec![("workflows/send@1", raw)])
            .err()
            .unwrap_or_default()
    };
    let with = |step: Value| {
        let mut wf = sending(&json!({ "as": "refused" }));
        wf["steps"].as_array_mut().unwrap().push(step);
        problems(wf)
    };
    let unsure =
        with(json!({ "name": "x", "node": "ext/note@1", "inputs": { "id": "${send.id}" } }));
    assert!(
        unsure.len() == 1 && unsure[0].contains("may not have run"),
        "{unsure:?}"
    );
    let unsure =
        with(json!({ "name": "x", "node": "ext/note@1", "inputs": { "c": "${refused.code}" } }));
    assert!(
        unsure.len() == 1 && unsure[0].contains("may not have run"),
        "{unsure:?}"
    );
    let sides = with(json!({ "conditions": [
        { "if": "${refused} != null", "steps": [{ "name": "y", "node": "ext/note@1", "inputs": { "c": "${refused.code}" } }] },
        { "else": [{ "name": "z", "node": "ext/note@1", "inputs": { "id": "${send.id}" } }] }
    ] }));
    assert_eq!(sides, Vec::<String>::new());

    let unknown = problems(sending(&json!({ "as": "refused", "codes": ["busy"] })));
    assert!(
        unknown.len() == 1 && unknown[0].contains("busy"),
        "{unknown:?}"
    );
    let taken = problems(sending(&json!({ "as": "told" })));
    assert!(
        taken.iter().any(|p| p.contains("Two steps are named")),
        "{taken:?}"
    );
    let mut held = sending(&json!({ "as": "refused" }));
    held["steps"] = json!([{ "transaction": "tx", "steps": held["steps"] }]);
    assert!(
        problems(held)
            .iter()
            .any(|p| p.contains("rolls the block back"))
    );
}

/// Sends to each of a list, and notes what came of it.
fn sending_each(catch: &Value) -> Value {
    json!({
        "name": "send", "version": "1.0.0",
        "steps": [
            { "name": "list", "node": "data/map@1", "inputs": { "value": ["a", "b", "c"] } },
            { "name": "send", "node": "ext/send@1", "each": "${list.value}", "catch": catch },
            { "name": "told", "node": "ext/note@1", "each": "${refused}",
              "inputs": { "which": "${item.index}", "why": "${item.code}", "status": "${item.details.status}" } }
        ],
        "result": { "sent": "${send}" }
    })
}

/// An item that fails stops no other: each is tried, and its error says which one it was.
#[tokio::test]
async fn with_items_each_failure_is_taken_alone() {
    let raw = sending_each(&json!({ "as": "refused", "items": true }));
    let w = world(&["refused"], false, vec![("workflows/send@1", raw.clone())]).unwrap();
    let sent = json!({ "sent": [null, { "id": "m1" }, { "id": "m1" }] });
    assert_eq!(w.finish().await.unwrap(), sent);
    assert_eq!(
        w.seen(),
        [json!({ "which": 0, "why": "refused", "status": 400 })]
    );

    let w = world(&[], false, vec![("workflows/send@1", raw)]).unwrap();
    let all = json!({ "sent": [{ "id": "m1" }, { "id": "m1" }, { "id": "m1" }] });
    assert_eq!(w.finish().await.unwrap(), all);
    assert_eq!((w.sends(), w.seen().len()), (3, 0));
}

/// A passing error of one item is retried while the others are tried once; what was taken before
/// the retry stays taken.
#[tokio::test]
async fn with_items_only_the_passing_failure_is_tried_again() {
    let raw = sending_each(&json!({ "as": "refused", "items": true }));
    let w = world(&["refused", "down"], true, vec![("workflows/send@1", raw)]).unwrap();
    let sent = json!({ "sent": [null, { "id": "m1" }, { "id": "m1" }] });
    assert_eq!(w.finish().await.unwrap(), sent);
    assert_eq!(w.sends(), 4);
    assert_eq!(w.seen().len(), 1);
}

/// A code the `catch` does not name fails the run, and starts no other item.
#[tokio::test]
async fn with_items_another_code_still_fails_the_run() {
    let raw = sending_each(&json!({ "as": "refused", "codes": ["down"], "items": true }));
    let w = world(&["refused"], false, vec![("workflows/send@1", raw)]).unwrap();
    assert_eq!(w.finish().await.unwrap_err().code, "refused");
    assert_eq!(w.sends(), 1);
}

#[test]
fn the_check_knows_a_list_with_holes() {
    let problems = |raw: Value| {
        world(&[], false, vec![("workflows/send@1", raw)])
            .err()
            .unwrap_or_default()
    };
    let items = json!({ "as": "refused", "items": true });
    let mut wf = sending_each(&items);
    wf["result"] = json!({ "id": "${send.0.id}" });
    let found = problems(wf);
    assert!(found.iter().any(|p| p.contains("null")), "{found:?}");

    let found = problems(sending(&items));
    assert!(
        found.iter().any(|p| p.contains("has no \"each\"")),
        "{found:?}"
    );
    let mut wf = sending_each(&items);
    wf["steps"][1]["until"] = json!("${send.id} == \"m1\"");
    let found = problems(wf);
    assert!(
        found.iter().any(|p| p.contains("Leave one of the two out")),
        "{found:?}"
    );
}
