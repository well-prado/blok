//! A durable http run that retries (ADR 0022, ADR 0028):
//!
//! - BLOK-148: the retry reads the request's real cookies and headers, which the journal keeps
//!   while the run is open (ADR 0030 addendum); once the run ends they are redacted.
//! - BLOK-149: a step's `"retries": 0` fails the run at once, so the route answers the error now
//!   instead of `202 {"status": "retrying"}`.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, NodeContract, Workflow};
use blok_engine::{Engine, EngineBuilder, NodeContext, NodeHandler, REDACTED, RunJournal};
use blok_http::{AnswerOptions, HeaderValue, HttpRequest, answer, http_binding};
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};

const STATE: &str = "st-4f9c-oidc";

/// Records the `state` it was given; fails with a retryable `timeout` on its first `fail_first`
/// calls.
struct Recorder {
    contract: NodeContract,
    calls: AtomicU32,
    fail_first: u32,
    seen: Mutex<Vec<Value>>,
}

#[async_trait]
impl NodeHandler for Recorder {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        self.seen.lock().unwrap().push(input["state"].clone());
        if self.calls.fetch_add(1, Ordering::SeqCst) < self.fail_first {
            return Err(BlokError::new(
                "timeout",
                "the identity provider did not answer",
                &self.contract.id,
                ErrorCategory::Timeout,
            )
            .with_retryable(true));
        }
        Ok(json!({ "state": input["state"] }))
    }
}

fn seen(id: &str, effects: &str, fail_first: u32) -> Arc<Recorder> {
    let contract = serde_json::from_value(json!({
        "id": id,
        "input": { "type": "object", "properties": { "state": { "type": "string" } },
                   "required": ["state"], "additionalProperties": false },
        "output": { "type": "object", "properties": { "state": { "type": "string" } },
                    "additionalProperties": false },
        "effects": [effects],
        "errors": ["timeout"]
    }))
    .unwrap();
    Arc::new(Recorder {
        contract,
        calls: AtomicU32::new(0),
        fail_first,
        seen: Mutex::new(Vec::new()),
    })
}

fn callback(token_step: &Value) -> Workflow {
    serde_json::from_value(json!({
        "name": "callback",
        "trigger": { "http": { "method": "POST", "path": "/oidc/callback", "errors": { "timeout": 504 } } },
        "steps": [
            { "name": "check", "node": "oidc/check-state@1",
              "inputs": { "state": "${request.cookies.oidc_state}" } },
            token_step
        ],
        "result": "${token}"
    }))
    .unwrap()
}

fn engine_with(wf: &Workflow, nodes: [Arc<Recorder>; 2], store: &Arc<MemoryStore>) -> Engine {
    let [check, token] = nodes;
    let (engine, _) = EngineBuilder::new()
        .node(check)
        .node(token)
        .workflow("workflows/callback@1", wf.clone())
        .journal(Arc::clone(store) as Arc<dyn RunJournal>)
        .build()
        .unwrap();
    engine
}

fn request() -> HttpRequest {
    let mut req = HttpRequest {
        method: "POST".to_owned(),
        body: json!({}),
        ..HttpRequest::default()
    };
    req.headers.insert(
        "cookie".to_owned(),
        HeaderValue::Single(format!("oidc_state={STATE}; theme=dark")),
    );
    req
}

#[tokio::test]
async fn a_retried_run_reads_the_real_cookie_and_an_ended_one_forgets_it() {
    let store = Arc::new(MemoryStore::new());
    let check = seen("oidc/check-state@1", "db", 0);
    let token = seen("oidc/token@1", "http", 1);
    let wf = callback(&json!({ "name": "token", "node": "oidc/token@1",
                              "inputs": { "state": "${request.cookies.oidc_state}" } }));
    let engine = engine_with(&wf, [Arc::clone(&check), Arc::clone(&token)], &store);
    let binding = http_binding("workflows/callback@1", &wf, &BTreeMap::new())
        .unwrap()
        .unwrap();

    let first = answer(&binding, &engine, &request(), &AnswerOptions::default()).await;
    assert_eq!(first.status, 202, "{}", first.body);
    assert_eq!(first.body["status"], "retrying");
    let run_id = first.body["runId"].as_str().unwrap().to_owned();

    let done = engine.resume_run(&run_id).await.unwrap();
    assert_eq!(done["state"], STATE);
    assert_eq!(
        *token.seen.lock().unwrap(),
        vec![json!(STATE), json!(STATE)]
    );
    assert_eq!(
        *check.seen.lock().unwrap(),
        vec![json!(STATE)],
        "check replayed"
    );

    let record = store.get_run(&run_id).await.unwrap().unwrap();
    assert_eq!(record.input["cookies"]["oidc_state"], REDACTED);
    assert_eq!(record.input["headers"]["cookie"], REDACTED);
}

/// BLOK-238: a card in a header the project never stores is not in the open run either, whatever its
/// workflow reads; the credential headers beside it are kept as before.
#[tokio::test]
async fn a_header_never_stored_is_not_in_an_open_run() {
    const CARD: &str = "4242424242424242";
    let store = Arc::new(MemoryStore::new());
    let check = seen("oidc/check-state@1", "db", 0);
    let token = seen("oidc/token@1", "http", 1);
    let wf = callback(&json!({ "name": "token", "node": "oidc/token@1",
                              "inputs": { "state": "${request.headers.x-card-secret}" } }));
    let (engine, _) = EngineBuilder::new()
        .node(check)
        .node(Arc::clone(&token) as Arc<dyn NodeHandler>)
        .workflow("workflows/callback@1", wf.clone())
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .never_store(["X-Card-Secret"])
        .build()
        .unwrap();
    let binding = http_binding("workflows/callback@1", &wf, &BTreeMap::new())
        .unwrap()
        .unwrap();
    let mut request = request();
    for (name, value) in [("x-card-secret", CARD), ("x-api-key", "key-kept")] {
        let value = HeaderValue::Single(value.to_owned());
        request.headers.insert(name.to_owned(), value);
    }

    let first = answer(&binding, &engine, &request, &AnswerOptions::default()).await;
    assert_eq!(first.status, 202, "{}", first.body);
    let run_id = first.body["runId"].as_str().unwrap().to_owned();
    let open = store.get_run(&run_id).await.unwrap().unwrap();
    assert!(!open.input.to_string().contains(CARD), "{}", open.input);
    assert_eq!(open.input["headers"]["x-card-secret"], REDACTED);
    assert_eq!(open.input["headers"]["x-api-key"], "key-kept");
    assert_eq!(open.input["cookies"]["oidc_state"], STATE);

    engine.resume_run(&run_id).await.unwrap();
    // The first attempt had the card; the retry reads the placeholder, never the card.
    let seen = token.seen.lock().unwrap().clone();
    assert_eq!(seen, vec![json!(CARD), json!(REDACTED)]);
}

#[tokio::test]
async fn a_step_with_retries_0_answers_its_error_now() {
    let store = Arc::new(MemoryStore::new());
    let check = seen("oidc/check-state@1", "db", 0);
    let token = seen("oidc/token@1", "http", 1);
    let wf = callback(
        &json!({ "name": "token", "node": "oidc/token@1", "retries": 0,
                              "inputs": { "state": "${request.cookies.oidc_state}" } }),
    );
    let engine = engine_with(&wf, [check, Arc::clone(&token)], &store);
    let binding = http_binding("workflows/callback@1", &wf, &BTreeMap::new())
        .unwrap()
        .unwrap();

    let ans = answer(&binding, &engine, &request(), &AnswerOptions::default()).await;
    assert_eq!(
        (ans.status, &ans.body["error"]),
        (504, &json!("timeout")),
        "{}",
        ans.body
    );
    assert_eq!(token.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_step_with_retries_1_is_tried_twice_then_answers_its_error() {
    let store = Arc::new(MemoryStore::new());
    let check = seen("oidc/check-state@1", "db", 0);
    let token = seen("oidc/token@1", "http", 5);
    let wf = callback(
        &json!({ "name": "token", "node": "oidc/token@1", "retries": 1,
                              "inputs": { "state": "${request.cookies.oidc_state}" } }),
    );
    let engine = engine_with(&wf, [check, Arc::clone(&token)], &store);
    let binding = http_binding("workflows/callback@1", &wf, &BTreeMap::new())
        .unwrap()
        .unwrap();

    let first = answer(&binding, &engine, &request(), &AnswerOptions::default()).await;
    assert_eq!(first.body["status"], "retrying", "{}", first.body);
    let run_id = first.body["runId"].as_str().unwrap().to_owned();
    let second = engine.resume_run(&run_id).await.unwrap_err();
    assert_eq!(second.code, "timeout", "{second}");
    assert_eq!(token.calls.load(Ordering::SeqCst), 2);
}
