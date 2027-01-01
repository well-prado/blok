//! CLOUD-6: Studio's Queues page reads each queue's depth, rate and dead letters, and puts dead
//! letters back, through `/__blok/api/queues*`; payloads and errors go out redacted (ADR 0030).
#![allow(clippy::unwrap_used, clippy::panic, clippy::too_many_lines)]

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use blok_domain::{
    BlokError, Entry, JsonSchema, NodeContract, OrderedInputs, QueueTrigger, Step, Trigger,
    Workflow,
};
use blok_engine::{
    DeadReason, DispatchItem, DispatchStore, EngineBuilder, NodeContext, NodeHandler, TraceStore,
};
use blok_server::BlokServerBuilder;
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};
use tower::ServiceExt;

const PASSWORD: &str = "pw-queue-secret";
const WF: &str = "workflows/send-email@1";

struct Noop(NodeContract);

#[async_trait]
impl NodeHandler for Noop {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, _input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        Ok(json!({}))
    }
}

fn consumer() -> Workflow {
    Workflow {
        input: None,
        schema: None,
        name: "Send email".to_owned(),
        description: None,
        version: Some("1.0.0".to_owned()),
        trigger: Some(Trigger {
            release: None,
            http: None,
            cron: None,
            queue: Some(QueueTrigger {
                name: "emails".to_owned(),
                concurrency: Some(2),
                max_attempts: Some(4),
                dead_letter: true,
                fair: false,
            }),
            mcp: None,
            stream: None,
            channel: None,
            runs: None,
        }),
        steps: vec![Entry::Step(Step {
            name: "send".to_owned(),
            node: "noop@1".to_owned(),
            inputs: OrderedInputs::new(),
            connect: BTreeMap::new(),
            sealed: BTreeMap::new(),
            stream: None,
            condition: None,
            each: None,
            concurrency: None,
            until: None,
            retries: None,
            deadline: None,
            off: false,
            never_store: false,
            on_error: None,
            catch: None,
            undo: None,
            output: None,
        })],
        result: None,
        response: None,
        tags: std::collections::BTreeMap::new(),
        timeout: None,
        never_store: false,
        continuous: false,
    }
}

fn now_ms() -> u64 {
    u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(body)
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

/// Queues `id` on `queue`, then moves it to the dead letters with `error`.
async fn bury(store: &MemoryStore, queue: &str, id: &str, error: &Value) {
    let now = now_ms();
    let item = DispatchItem {
        id: id.to_owned(),
        queue: queue.to_owned(),
        payload: json!({ "to": "a@b.dev", "password": PASSWORD }),
        attempts: 3,
        created_at_ms: now,
        ..DispatchItem::default()
    };
    store.enqueue(&item).await.unwrap();
    let claimed = store
        .claim_ranked(queue, "w1", 30_000, now)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, id);
    let dead = store
        .dead_letter(id, "w1", DeadReason::AttemptsExhausted, error, now)
        .await
        .unwrap();
    assert!(dead);
}

fn app_with(store: &Arc<MemoryStore>) -> (Router, Arc<blok_engine::Engine>) {
    let (engine, shapes) = EngineBuilder::new()
        .node(Arc::new(Noop(NodeContract::new(
            "noop@1",
            JsonSchema::object(BTreeMap::default(), Vec::new()),
            JsonSchema::object(BTreeMap::default(), Vec::new()),
        ))))
        .workflow(WF, consumer())
        .trace_store(Arc::clone(store) as Arc<dyn TraceStore>)
        .build()
        .unwrap();
    let engine = Arc::new(engine);
    let app = BlokServerBuilder::new(
        Arc::clone(&engine),
        vec![(WF.to_owned(), consumer())],
        shapes,
    )
    .trace_store(Arc::clone(store) as Arc<dyn TraceStore>)
    .dispatch_store(Arc::clone(store) as Arc<dyn DispatchStore>)
    .build()
    .unwrap()
    .into_router();
    (app, engine)
}

#[tokio::test]
async fn studio_lists_queues_and_redrives_dead_letters() {
    let store = Arc::new(MemoryStore::new());
    let (app, engine) = app_with(&store);
    let error = json!({ "code": "smtp_down", "message": format!("send failed: {{\"password\":\"{PASSWORD}\"}}") });
    bury(&store, "emails", "job_1", &error).await;
    bury(&store, "emails", "job_2", &error).await;
    bury(&store, "other", "job_x", &error).await;
    let pending = DispatchItem {
        id: "job_3".to_owned(),
        queue: "emails".to_owned(),
        payload: json!({}),
        created_at_ms: now_ms(),
        ..DispatchItem::default()
    };
    store.enqueue(&pending).await.unwrap();
    engine.call(WF, json!({})).await.unwrap();

    let (status, list) = call(&app, "GET", "/__blok/api/queues", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let emails = list["queues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["queue"] == "emails")
        .unwrap();
    assert_eq!(emails["ready"], 1);
    assert_eq!(emails["dead"], 2);
    assert_eq!(emails["depth"], 1);
    assert_eq!(emails["deadLetter"], true);
    assert_eq!(emails["maxAttempts"], 4);
    assert_eq!(emails["consumers"], json!([WF]));
    assert_eq!(emails["rate"]["processed"], 1, "{emails}");

    let (status, dead) = call(&app, "GET", "/__blok/api/queues/emails/dead", None).await;
    assert_eq!(status, StatusCode::OK);
    let rows = dead["dead"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["reason"], "attempts_exhausted");
    assert_eq!(rows[0]["error"]["code"], "smtp_down");
    assert!(!dead.to_string().contains(PASSWORD), "{dead}");

    // An id of another queue is not moved from this queue's page.
    let body = json!({ "ids": ["job_1", "job_x"] });
    let (status, retried) = call(&app, "POST", "/__blok/api/queues/emails/retry", Some(body)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(retried["retried"], 1);
    assert_eq!(retried["missing"], json!(["job_x"]));

    let body = json!({ "all": true });
    let (_, retried) = call(&app, "POST", "/__blok/api/queues/emails/retry", Some(body)).await;
    assert_eq!(retried["retried"], 1);
    let (_, dead) = call(&app, "GET", "/__blok/api/queues/emails/dead", None).await;
    assert_eq!(dead["dead"], json!([]));
    let (_, other) = call(&app, "GET", "/__blok/api/queues/other/dead", None).await;
    assert_eq!(other["dead"].as_array().unwrap().len(), 1);

    let (status, _) = call(
        &app,
        "POST",
        "/__blok/api/queues/emails/retry",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn without_a_queue_store_studio_says_so() {
    let (engine, shapes) = EngineBuilder::new().build().unwrap();
    let app = BlokServerBuilder::new(Arc::new(engine), Vec::new(), shapes)
        .build()
        .unwrap()
        .into_router();
    let (status, body) = call(&app, "GET", "/__blok/api/queues", None).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(body["error"], "dispatch_store_not_configured");
}
