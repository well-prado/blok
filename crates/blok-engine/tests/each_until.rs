//! An `each` with `until` (BLOK-419): one item at a time, and none after the one that says stop.
//! `workflow/describe@1` says what a workflow takes: its own `input`, or what its steps read.
#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use blok_domain::{BlokError, NodeContract, Workflow};
use blok_engine::{CallOptions, EngineBuilder, NodeContext, NodeHandler};
use serde_json::{Value, json};

/// Counts its calls and answers whether `n` is `last`, or what the call `before` had.
struct Look {
    contract: NodeContract,
    seen: Arc<Mutex<Vec<i64>>>,
}

#[async_trait]
impl NodeHandler for Look {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, _: &NodeContext) -> Result<Value, BlokError> {
        let n = input["n"].as_i64().unwrap();
        self.seen.lock().unwrap().push(n);
        let done = input["n"] == input["last"] || input["n"] == input["before"]["n"];
        Ok(json!({ "n": n, "done": done }))
    }
}

fn workflow(doc: Value) -> Workflow {
    serde_json::from_value(doc).unwrap()
}

fn builder(seen: &Arc<Mutex<Vec<i64>>>) -> EngineBuilder {
    let contract = json!({
        "id": "t/look@1",
        "input": { "type": "object" },
        "output": { "type": "object", "additionalProperties": false, "required": ["n", "done"],
            "properties": { "n": { "type": "integer" }, "done": { "type": "boolean" } } }
    });
    let contract = serde_json::from_value(contract).unwrap();
    let seen = Arc::clone(seen);
    EngineBuilder::new().node(Arc::new(Look { contract, seen }))
}

fn looks(more: &Value) -> Workflow {
    let mut step = json!({ "name": "look", "node": "t/look@1", "each": "${request.body.items}",
        "until": "${look.done} == true", "inputs": { "n": "${item}", "last": "${request.body.last}" } });
    let fields = step.as_object_mut().unwrap();
    fields.extend(more.as_object().unwrap().clone());
    fields.retain(|_, value| !value.is_null());
    workflow(json!({ "name": "looks", "steps": [step], "result": "${look}" }))
}

async fn ran(last: i64) -> (Value, Vec<i64>) {
    let seen = Arc::default();
    let (engine, _) = builder(&seen)
        .workflow("workflows/looks@1", looks(&json!({})))
        .build()
        .unwrap();
    let body = json!({ "body": { "items": [1, 2, 3], "last": last } });
    let run = engine.call_with_options("workflows/looks@1", body, CallOptions::default());
    let output = run.await.unwrap();
    let seen = seen.lock().unwrap().clone();
    (output, seen)
}

#[tokio::test]
async fn the_items_after_the_one_that_says_stop_do_not_run() {
    let (output, seen) = ran(2).await;
    assert_eq!(seen, [1, 2]);
    let kept = json!([{ "n": 1, "done": false }, { "n": 2, "done": true }]);
    assert_eq!(output, kept);
    // Nobody says stop: all of them run.
    assert_eq!(ran(9).await.1, [1, 2, 3]);
}

/// Each item reads what the one before it answered, null for the first.
#[tokio::test]
async fn an_item_reads_what_the_one_before_it_answered() {
    let seen = Arc::default();
    let inputs = json!({ "inputs": { "n": "${item}", "before": "${look}" } });
    let (engine, _) = builder(&seen)
        .workflow("workflows/looks@1", looks(&inputs))
        .build()
        .unwrap();
    let body = json!({ "body": { "items": [1, 2, 2, 3] } });
    let run = engine.call_with_options("workflows/looks@1", body, CallOptions::default());
    run.await.unwrap();
    assert_eq!(*seen.lock().unwrap(), [1, 2, 2]);
}

#[test]
fn until_needs_an_each_that_runs_one_item_at_a_time() {
    let refused = |more: Value| {
        let built = builder(&Arc::default())
            .workflow("workflows/looks@1", looks(&more))
            .build();
        built.err().unwrap().join(" | ")
    };
    let alone = refused(json!({ "each": null, "inputs": { "n": 1, "last": 1 } }));
    assert!(alone.contains("the step has none"), "{alone}");
    let many = refused(json!({ "concurrency": 2 }));
    assert!(many.contains("one at a time"), "{many}");
    let typo = refused(json!({ "until": "${look.dnoe} == true" }));
    assert!(typo.contains("dnoe"), "{typo}");
}

#[tokio::test]
async fn a_workflow_says_what_it_takes() {
    let input = json!({ "type": "object", "required": ["n"], "additionalProperties": false,
        "properties": { "n": { "type": "integer", "description": "How many." } } });
    let declared = workflow(
        json!({ "name": "declared", "description": "Counts.", "input": input,
        "steps": [{ "name": "look", "node": "t/look@1", "inputs": { "n": "${request.body.n}" } }] }),
    );
    let asks = workflow(json!({ "name": "asks",
        "steps": [{ "name": "said", "node": "workflow/describe@1", "inputs": { "ids": "${request.body.ids}" } }],
        "result": "${said.workflows}" }));
    let built = builder(&Arc::default())
        .workflow("workflows/declared@1", declared)
        .workflow("workflows/asks@1", asks);
    let (engine, _) = built.build().unwrap();
    let ask = |ids: Value| {
        let body = json!({ "body": { "ids": ids } });
        engine.call_with_options("workflows/asks@1", body, CallOptions::default())
    };
    let said = ask(json!(["workflows/declared@1"])).await.unwrap();
    assert_eq!(said[0]["description"], "Counts.");
    assert_eq!(said[0]["input"], input);
    let unknown = ask(json!(["workflows/nope@1"])).await.err().unwrap();
    assert_eq!(unknown.code, "not_found");
}

/// BLOK-766: a caller learns that a workflow only computes, through the ones it calls too.
#[tokio::test]
async fn a_workflow_says_whether_it_may_do_something() {
    let steps = |steps: Value| workflow(json!({ "name": "w", "steps": steps }));
    let slug = json!({ "name": "s", "node": "text/slug@1", "inputs": { "text": "a b" } });
    let own = json!({ "name": "own", "node": "t/look@1", "inputs": { "n": 1 } });
    let mut off = own.clone();
    off["off"] = json!(true);
    let call = |id: &str| json!({ "name": "call", "node": id, "inputs": {} });
    let queue = json!({ "name": "later", "node": "queue/enqueue@1", "inputs": { "queue": "mails", "payload": {} } });
    let asks = workflow(json!({ "name": "asks",
        "steps": [{ "name": "said", "node": "workflow/describe@1", "inputs": { "ids": "${request.body.ids}" } }],
        "result": "${said.workflows}" }));
    let (engine, _) = builder(&Arc::default())
        .workflow("workflows/writes@1", steps(json!([slug, off])))
        .workflow(
            "workflows/calls@1",
            steps(json!([call("workflows/writes@1")])),
        )
        .workflow("workflows/queues@1", steps(json!([slug, queue])))
        .workflow(
            "workflows/through@1",
            steps(json!([call("workflows/queues@1")])),
        )
        // A node of the project may do more than its contract says.
        .workflow("workflows/own@1", steps(json!([own])))
        .workflow("workflows/asks@1", asks)
        .build()
        .unwrap();
    for (id, acts) in [
        ("writes", false),
        ("calls", false),
        ("queues", true),
        ("through", true),
        ("own", true),
    ] {
        let body = json!({ "body": { "ids": [format!("workflows/{id}@1")] } });
        let said = engine.call_with_options("workflows/asks@1", body, CallOptions::default());
        assert_eq!(said.await.unwrap()[0]["acts"], acts, "{id}");
    }
}

/// What a built-in node does beyond computing is in its effects: `acts` counts on it.
#[test]
fn built_in_nodes_that_act_say_so() {
    let quiet = |id: &str| {
        let all = blok_engine::system_contracts();
        let node = all.into_iter().find(|contract| contract.id == id).unwrap();
        let mut effects = node.effects.iter();
        effects.all(|e| e.rsplit('.').next() == Some("read"))
    };
    for id in [
        "http/request@1",
        "db/write@1",
        "db/touch@1",
        "queue/enqueue@1",
        "stream/append@1",
        "stream/append-batch@1",
        "run/start@1",
        "run/signal@1",
        "run/cancel@1",
        "realtime/publish@1",
        "jwt/revoke@1",
    ] {
        assert!(!quiet(id), "{id}");
    }
    assert!(quiet("render/template@1") && quiet("db/query@1"));
}
