//! OTLP ingest of the three signals (BLOK-275): what the official exporters send reaches the
//! stores, and the answer is in their encoding.
#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use blok_domain::Workflow;
use blok_engine::{EngineBuilder, TraceStore};
use blok_promql::When;
use blok_server::otlp_ingest::Taken;
use blok_server::studio_api::observability::{
    Answer, Backends, LogCount, LogSearch, LogsBackend, MetricsBackend,
};
use blok_server::{BlokServerBuilder, ServerConfig};
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};
use tower::ServiceExt as _;

/// Keeps each request; `answer` is what it says of the next ones.
struct Kept {
    requests: Mutex<Vec<Value>>,
    answer: Mutex<Result<Taken, String>>,
}

impl Kept {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::new(Vec::new()),
            answer: Mutex::new(Ok(Taken::default())),
        })
    }

    fn take(&self, request: &Value) -> Result<Taken, String> {
        self.requests.lock().unwrap().push(request.clone());
        self.answer.lock().unwrap().clone()
    }
}

fn none() -> Answer {
    Answer {
        status: 200,
        body: String::new(),
    }
}

impl LogsBackend for Kept {
    fn search(&self, _search: &LogSearch) -> Answer {
        none()
    }
    fn count(&self, _count: &LogCount) -> Answer {
        none()
    }
    fn ingest_otlp(&self, request: &Value) -> Result<Taken, String> {
        self.take(request)
    }
}

impl MetricsBackend for Kept {
    fn query(&self, _query: &str, _when: When) -> Answer {
        none()
    }
    fn part(&self, _query: &str, _when: When) -> Answer {
        none()
    }
    fn ingest_otlp(&self, request: &Value) -> Result<Taken, String> {
        self.take(request)
    }
}

fn app(workflows: Vec<(String, Workflow)>, logs: &Arc<Kept>, metrics: &Arc<Kept>) -> Router {
    let mut engine = EngineBuilder::new();
    for (id, workflow) in &workflows {
        engine = engine.workflow(id.clone(), workflow.clone());
    }
    let (engine, shapes) = engine.build().unwrap();
    BlokServerBuilder::new(Arc::new(engine), workflows, shapes)
        .trace_store(Arc::new(MemoryStore::new()) as Arc<dyn TraceStore>)
        .observability(Backends {
            metrics: Some(Arc::clone(metrics) as Arc<dyn MetricsBackend>),
            runs: None,
            logs: Some(Arc::clone(logs) as Arc<dyn LogsBackend>),
            alerts: None,
        })
        .config(ServerConfig {
            enforce_runtime_readiness: false,
            ..ServerConfig::default()
        })
        .build()
        .unwrap()
        .into_router()
}

async fn post(app: &Router, path: &str, kind: &str, body: &[u8]) -> (StatusCode, String, Vec<u8>) {
    let request = Request::post(path).header("content-type", kind);
    let request = request.body(Body::from(body.to_vec())).unwrap();
    let answer = app.clone().oneshot(request).await.unwrap();
    let kind = answer.headers()["content-type"]
        .to_str()
        .unwrap()
        .to_owned();
    let status = answer.status();
    let body = to_bytes(answer.into_body(), usize::MAX).await.unwrap();
    (status, kind, body.to_vec())
}

const JSON: &str = "application/json";
const PROTOBUF: &str = "application/x-protobuf";

macro_rules! fixture {
    ($name:literal) => {
        include_bytes!(concat!("../../blok-otlp/tests/fixtures/", $name))
    };
}

#[tokio::test]
async fn the_official_exporters_logs_and_metrics_reach_the_stores_in_both_encodings() {
    let (logs, metrics) = (Kept::new(), Kept::new());
    let app = app(vec![], &logs, &metrics);
    for prefix in ["", "/__blok/otlp"] {
        for (path, json, protobuf) in [
            (
                "/v1/logs",
                &fixture!("logs.json")[..],
                &fixture!("logs.bin")[..],
            ),
            (
                "/v1/metrics",
                fixture!("metrics.json"),
                fixture!("metrics.bin"),
            ),
            (
                "/v1/traces",
                fixture!("traces.json"),
                fixture!("traces.bin"),
            ),
        ] {
            let path = format!("{prefix}{path}");
            let answer = post(&app, &path, JSON, json).await;
            assert_eq!(
                answer,
                (StatusCode::OK, JSON.to_owned(), b"{}".to_vec()),
                "{path}"
            );
            let answer = post(&app, &path, PROTOBUF, protobuf).await;
            assert_eq!(
                answer,
                (StatusCode::OK, PROTOBUF.to_owned(), vec![]),
                "{path}"
            );
        }
    }
    let logs = logs.requests.lock().unwrap();
    assert_eq!(logs.len(), 4);
    for request in logs.iter() {
        let record = &request["resourceLogs"][0]["scopeLogs"][0]["logRecords"][0];
        assert_eq!(record["body"]["stringValue"], "card declined");
        assert_eq!(record["traceId"], "4bf92f3577b34da6a3ce929d0e0e4736");
    }
    assert_eq!(metrics.requests.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn what_a_store_did_not_keep_is_said_and_an_error_asks_for_a_retry() {
    let (logs, metrics) = (Kept::new(), Kept::new());
    let app = app(vec![], &logs, &metrics);
    *logs.answer.lock().unwrap() = Ok(Taken {
        rejected: 2,
        why: "full".to_owned(),
    });
    let (status, _, body) = post(&app, "/v1/logs", JSON, b"{}").await;
    let body: Value = serde_json::from_slice(&body).unwrap();
    let partial =
        json!({ "partialSuccess": { "rejectedLogRecords": "2", "errorMessage": "full" } });
    assert_eq!((status, body), (StatusCode::OK, partial));

    *metrics.answer.lock().unwrap() = Err("not open".to_owned());
    let (status, kind, body) = post(&app, "/v1/metrics", PROTOBUF, b"").await;
    assert_eq!(
        (status, kind.as_str()),
        (StatusCode::SERVICE_UNAVAILABLE, PROTOBUF)
    );
    // google.rpc.Status: code = 503, message = "not open".
    assert_eq!(body, b"\x08\xf7\x03\x12\x08not open");
}

/// An app that takes the telemetry of its own users keeps the standard paths, also through a
/// parameter; BLOK's own ingest stays under `/__blok/otlp`.
#[tokio::test]
async fn an_app_route_keeps_the_standard_path() {
    for route in ["/v1/logs", "/v1/:signal", "/:version/logs"] {
        let workflow = json!({ "name": "otel", "version": "1.0.0",
            "trigger": { "http": { "method": "POST", "path": route } },
            "steps": [{ "name": "s", "node": "data/map@1", "inputs": { "mine": true } }] });
        let workflow: Workflow = serde_json::from_value(workflow).unwrap();
        let (logs, metrics) = (Kept::new(), Kept::new());
        let app = app(
            vec![("workflows/otel@1".to_owned(), workflow)],
            &logs,
            &metrics,
        );
        let (status, _, body) = post(&app, "/v1/logs", JSON, b"{}").await;
        let body = String::from_utf8(body).unwrap();
        assert_eq!(
            (status, body.as_str()),
            (StatusCode::OK, r#"{"mine":true}"#),
            "{route}"
        );
        assert!(logs.requests.lock().unwrap().is_empty());
        post(&app, "/__blok/otlp/v1/logs", JSON, b"{}").await;
        assert_eq!(logs.requests.lock().unwrap().len(), 1, "{route}");
    }
}
