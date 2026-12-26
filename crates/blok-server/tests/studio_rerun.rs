//! BLOK-417: `POST /__blok/api/runs/:id/rerun` runs an ended run again with its input, as a new run
//! linked to it. A secret the first run no longer keeps is asked for, never sent as a placeholder.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::Request;
use blok_domain::{BlokError, JsonSchema, NodeContract, Principal};
use blok_engine::{
    CallOptions, Engine, EngineBuilder, NodeContext, NodeHandler, RunJournal, RunRecord, RunStatus,
    TraceRun, TraceStore,
};
use blok_http::{Authenticator, HttpRequest};
use blok_server::{BlokServerBuilder, ServerConfig};
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};
use tower::ServiceExt;

struct Operator;

#[async_trait]
impl Authenticator for Operator {
    async fn authenticate(&self, _req: &HttpRequest) -> Option<Principal> {
        Some(Principal {
            subject: "ops_1".to_owned(),
            tenant_id: None,
            roles: vec![],
            scopes: vec!["blok:studio".to_owned()],
            claims: BTreeMap::new(),
        })
    }
}

/// Acts outside: keeps what it was given, and fails while told to.
struct Send {
    contract: NodeContract,
    sent: Arc<Mutex<Vec<Value>>>,
    down: Arc<AtomicBool>,
}

#[async_trait]
impl NodeHandler for Send {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        self.sent.lock().unwrap().push(input);
        if self.down.load(Ordering::SeqCst) {
            let down = BlokError::business("mail_refused", "Refused.", "mail/send@1");
            return Err(down.with_retryable(false));
        }
        Ok(json!({ "ok": true }))
    }
}

struct Bed {
    store: Arc<MemoryStore>,
    sent: Arc<Mutex<Vec<Value>>>,
    down: Arc<AtomicBool>,
    engine: Arc<Engine>,
    app: Router,
}

impl Bed {
    /// `inputs` is what the workflow of this version sends.
    fn new(store: &Arc<MemoryStore>, inputs: &Value) -> Self {
        let (sent, down) = (Arc::<Mutex<Vec<Value>>>::default(), Arc::default());
        let mut contract = NodeContract::new("mail/send@1", JsonSchema::any(), JsonSchema::any());
        contract.effects = vec!["email".to_owned()];
        let node = Send {
            contract,
            sent: Arc::clone(&sent),
            down: Arc::clone(&down),
        };
        let mails = json!({ "name": "Mails", "steps": [
            { "name": "mail", "node": "mail/send@1", "inputs": inputs }] });
        let waits =
            json!({ "name": "Waits", "result": 1, "steps": [{ "wait": { "event": "go" } }] });
        let (engine, shapes) = EngineBuilder::new()
            .node(Arc::new(node))
            .workflow("workflows/mails@1", serde_json::from_value(mails).unwrap())
            .workflow("workflows/waits@1", serde_json::from_value(waits).unwrap())
            .never_store(["x-card"])
            .journal(Arc::clone(store) as Arc<dyn RunJournal>)
            .build()
            .unwrap();
        let engine = Arc::new(engine);
        let app = BlokServerBuilder::new(Arc::clone(&engine), vec![], shapes)
            .journal(Arc::clone(store) as Arc<dyn RunJournal>)
            .trace_store(Arc::clone(store) as Arc<dyn TraceStore>)
            .config(ServerConfig {
                studio_require_auth: true,
                enforce_runtime_readiness: false,
                ..ServerConfig::default()
            })
            .authenticator(Arc::new(Operator))
            .build()
            .unwrap()
            .into_router();
        let store = Arc::clone(store);
        Self {
            store,
            sent,
            down,
            engine,
            app,
        }
    }

    async fn first(&self, id: &str, workflow: &str, input: Value) -> Result<Value, BlokError> {
        let options = CallOptions {
            run_id: Some(id.to_owned()),
            ..CallOptions::default()
        };
        self.engine
            .call_with_options(workflow, input, options)
            .await
    }

    async fn post(&self, path: &str, key: Option<&str>, body: &Value) -> (u16, Value) {
        let mut req = Request::post(format!("/__blok/api/runs/{path}"));
        if let Some(key) = key {
            req = req.header("idempotency-key", key);
        }
        let req = req.body(Body::from(body.to_string())).unwrap();
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status().as_u16();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn ended(&self, answer: &Value) -> RunRecord {
        let id = answer["runId"].as_str().unwrap();
        for _ in 0..500 {
            let run = self.store.get_run(id).await.unwrap().unwrap();
            if run.status.has_ended() {
                return run;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{id} did not end");
    }

    fn sent(&self) -> Vec<Value> {
        self.sent.lock().unwrap().clone()
    }
}

#[tokio::test]
async fn a_run_runs_again_with_its_input_once_per_key() {
    let store = Arc::new(MemoryStore::new());
    let bed = Bed::new(&store, &json!({ "to": "${request.body.to}" }));
    let input = json!({ "body": { "to": "ana" }, "headers": { "authorization": "Bearer x" } });
    bed.first("r1", "workflows/mails@1", input).await.unwrap();

    // The credential nobody reads is not missed.
    let (status, answer) = bed.post("r1/rerun", Some("k1"), &json!({})).await;
    assert_eq!(
        (status, &answer["retryOf"], &answer["repeats"]),
        (201, &json!("r1"), &json!(["mail"]))
    );
    let run = bed.ended(&answer).await;
    assert_eq!(run.status, RunStatus::Completed);
    let of = run.retry_of.unwrap();
    assert_eq!(
        (of.run_id.as_str(), of.by.as_deref()),
        ("r1", Some("ops_1"))
    );
    assert_eq!(bed.sent(), vec![json!({ "to": "ana" }); 2]);

    let (status, again) = bed.post("r1/rerun", Some("k1"), &json!({})).await;
    assert_eq!((status, &again["runId"]), (200, &answer["runId"]));
    let (status, other) = bed.post("r1/rerun", None, &json!({})).await;
    assert_eq!(status, 201);
    assert_ne!(other["runId"], answer["runId"]);
    bed.ended(&other).await;
    assert_eq!(bed.sent().len(), 3);

    // A run still open, one nobody knows, and a field nobody knows.
    bed.first("w1", "workflows/waits@1", json!({}))
        .await
        .unwrap_err();
    for (path, body, status, code) in [
        ("w1/rerun", json!({}), 409, "run_not_finished"),
        ("nobody/rerun", json!({}), 404, "run_not_found"),
        (
            "r1/rerun",
            json!({ "from": "mail" }),
            400,
            "invalid_request",
        ),
    ] {
        let (got, answer) = bed.post(path, None, &body).await;
        assert_eq!((got, &answer["error"]), (status, &json!(code)), "{path}");
    }
}

#[tokio::test]
async fn a_lost_secret_is_asked_for_and_never_sent_as_a_placeholder() {
    let store = Arc::new(MemoryStore::new());
    let reads = json!({ "to": "${request.body.to}", "password": "${request.body.password}",
        "key": "${request.headers.x-api-key}", "card": "${request.headers.x-card}" });
    let bed = Bed::new(&store, &reads);
    let input = json!({ "body": { "to": "ana", "password": "pw" },
        "headers": { "x-api-key": "k", "cookie": "sid=1", "x-card": "4242" } });
    bed.first("r1", "workflows/mails@1", input).await.unwrap();
    let missing = json!(["/body/password", "/headers/x-api-key", "/headers/x-card"]);

    let (status, plan) = bed.post("r1/rerun", None, &json!({ "dryRun": true })).await;
    assert_eq!((status, &plan["missing"]), (200, &missing));
    assert_eq!(plan["repeats"], json!(["mail"]));
    let (status, refused) = bed.post("r1/rerun", None, &json!({})).await;
    assert_eq!((status, &refused["error"]), (409, &json!("input_not_kept")));
    assert_eq!(refused["missing"], missing);

    // Only what is missing can be given, and never a header no run may store.
    for place in ["/body/to", "/headers/x-card"] {
        let body = json!({ "fill": { place: "x" } });
        let (status, _) = bed.post("r1/rerun", None, &body).await;
        assert_eq!(status, 400, "{place}");
    }
    assert_eq!(bed.sent().len(), 1);

    let reads = json!({ "password": "${request.body.password}" });
    let fixed = Bed::new(&store, &reads);
    let body = json!({ "fill": { "/body/password": "pw2" } });
    let (status, answer) = fixed.post("r1/rerun", None, &body).await;
    assert_eq!(status, 201, "{answer}");
    let run = fixed.ended(&answer).await;
    assert_eq!(fixed.sent(), vec![json!({ "password": "pw2" })]);
    assert_eq!(run.input["body"]["password"], "[REDACTED]");
}

#[tokio::test]
async fn it_runs_on_the_workflow_of_now_or_on_the_first_ones() {
    let store = Arc::new(MemoryStore::new());
    let old = Bed::new(&store, &json!({ "text": "old" }));
    old.first("r1", "workflows/mails@1", json!({}))
        .await
        .unwrap();
    let new = Bed::new(&store, &json!({ "text": "new" }));
    for (version, text) in [("current", "new"), ("original", "old")] {
        let (status, answer) = new
            .post("r1/rerun", None, &json!({ "version": version }))
            .await;
        assert_eq!(status, 201, "{answer}");
        new.ended(&answer).await;
        assert_eq!(new.sent().last().unwrap(), &json!({ "text": text }));
    }
}

#[tokio::test]
async fn the_failed_runs_of_an_error_run_again_each_once() {
    let store = Arc::new(MemoryStore::new());
    let bed = Bed::new(&store, &json!({ "to": "${request.body.to}" }));
    bed.down.store(true, Ordering::SeqCst);
    for (n, code) in ["mail_refused", "mail_refused", "timeout"]
        .iter()
        .enumerate()
    {
        let id = format!("f{n}");
        bed.first(&id, "workflows/mails@1", json!({ "body": { "to": n } }))
            .await
            .unwrap_err();
        let run = TraceRun {
            run_id: id,
            workflow_id: "workflows/mails@1".to_owned(),
            ok: false,
            error_code: Some((*code).to_owned()),
            duration_ms: 1.0,
            started_at_ms: 1,
            trace_id: None,
            parent_span_id: None,
            facts: blok_engine::RunFacts::default(),
        };
        TraceStore::save_run(&*store, &run).await.unwrap();
    }
    bed.down.store(false, Ordering::SeqCst);
    let ask = json!({ "code": "mail_refused" });
    let (status, answer) = bed.post("rerun", None, &ask).await;
    assert_eq!(status, 200, "{answer}");
    let reruns = answer["reruns"].as_array().unwrap();
    assert_eq!(reruns.len(), 2, "{answer}");
    for new in reruns {
        assert_eq!(bed.ended(new).await.status, RunStatus::Completed);
    }
    let (_, again) = bed.post("rerun", None, &ask).await;
    assert_eq!(again, json!({ "reruns": [], "skipped": [] }));
    assert_eq!(bed.post("rerun", None, &json!({})).await.0, 400);
    assert_eq!(bed.sent().len(), 5);
}
