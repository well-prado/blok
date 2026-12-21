//! CLOUD-15: a trace that leaves BLOK through an outside (non-BLOK) service and comes back shows
//! whole in Studio. Route `/a` calls the outside service with `http/request@1`; the outside
//! service makes a span of its own under the `traceparent` it got, posts it to `/v1/traces` and
//! calls route `/b` with its span as parent. Studio's spans endpoint of either run returns one tree.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use blok_domain::{BlokError, JsonSchema, NodeContract, Workflow};
use blok_engine::{EngineBuilder, NodeContext, NodeHandler, TraceStore};
use blok_server::{
    BlokServerBuilder, ReqwestHttpClient, ServerConfig, TraceContext, observe_request,
};
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};
use tokio::net::TcpListener;

struct PingNode(NodeContract);

#[async_trait]
impl NodeHandler for PingNode {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, _input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        Ok(json!({ "pong": true }))
    }
}

fn ping_contract() -> NodeContract {
    let mut out = BTreeMap::new();
    out.insert("pong".to_owned(), JsonSchema::kind("boolean"));
    NodeContract::new(
        "demo/ping@1",
        JsonSchema::object(BTreeMap::new(), vec![]),
        JsonSchema::object(out, vec!["pong".to_owned()]).closed(),
    )
}

/// The span the outside service makes for the request it answers.
const OUTSIDE_SPAN: &str = "5ca1ab1e0ddba11f";

/// The outside service: an OpenTelemetry-instrumented server, by hand.
async fn hop(State(blok): State<String>, headers: HeaderMap) -> Json<Value> {
    let incoming = headers
        .get("traceparent")
        .and_then(|v| v.to_str().ok())
        .and_then(TraceContext::parse)
        .expect("BLOK sent a traceparent");
    let trace = incoming.trace_id_hex();
    let otlp = json!({ "resourceSpans": [{
        "resource": { "attributes": [{ "key": "service.name", "value": { "stringValue": "inventory" } }] },
        "scopeSpans": [{ "scope": { "name": "manual" }, "spans": [{
            "traceId": trace, "spanId": OUTSIDE_SPAN,
            "parentSpanId": format!("{:016x}", incoming.span_id),
            "name": "POST /hop", "kind": 2,
            "startTimeUnixNano": "1700000000000000000", "endTimeUnixNano": "1700000000002000000",
            "status": { "code": 1 },
            "attributes": [{ "key": "http.route", "value": { "stringValue": "/hop" } }]
        }] }]
    }] });
    let client = reqwest::Client::new();
    let posted = client
        .post(format!("{blok}/v1/traces"))
        .json(&otlp)
        .send()
        .await
        .unwrap();
    assert!(posted.status().is_success(), "{}", posted.status());
    let back = client
        .post(format!("{blok}/b"))
        .header("traceparent", format!("00-{trace}-{OUTSIDE_SPAN}-01"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert!(back.status().is_success(), "{}", back.status());
    Json(json!({ "hopped": true }))
}

async fn listener() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    (listener, base)
}

fn workflows(outside: &str) -> Vec<(String, Workflow)> {
    let a = json!({ "name": "a", "version": "1.0.0",
        "trigger": { "http": { "method": "POST", "path": "/a", "errors": {
            "http_busy": 503, "http_lost": 504, "http_refused": 502, "http_unreachable": 502 } } },
        "steps": [{ "name": "hop", "node": "http/request@1",
                    "inputs": { "method": "POST", "url": format!("{outside}/hop"), "body": {} } }] });
    let b = json!({ "name": "b", "version": "1.0.0",
        "trigger": { "http": { "method": "POST", "path": "/b" } },
        "steps": [{ "name": "ping", "node": "demo/ping@1", "inputs": {} }] });
    vec![
        (
            "workflows/a@1".to_owned(),
            serde_json::from_value(a).unwrap(),
        ),
        (
            "workflows/b@1".to_owned(),
            serde_json::from_value(b).unwrap(),
        ),
    ]
}

/// Starts the BLOK app and the outside service; returns the app's base URL.
async fn start() -> String {
    let (blok_listener, blok) = listener().await;
    let (outside_listener, outside) = listener().await;
    let store = Arc::new(MemoryStore::new());
    let wfs = workflows(&outside);
    let mut builder = EngineBuilder::new()
        .http(Arc::new(ReqwestHttpClient::new()))
        .node(Arc::new(PingNode(ping_contract())))
        .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>);
    for (id, wf) in &wfs {
        builder = builder.workflow(id.clone(), wf.clone());
    }
    let (engine, shapes) = builder.build().unwrap();
    let app = BlokServerBuilder::new(Arc::new(engine), wfs, shapes)
        .trace_store(store as Arc<dyn TraceStore>)
        .config(ServerConfig {
            enforce_runtime_readiness: false,
            ..ServerConfig::default()
        })
        .build()
        .unwrap()
        .into_router()
        .layer(axum::middleware::from_fn(observe_request));
    tokio::spawn(async move { axum::serve(blok_listener, app).await });
    let outside_app = axum::Router::new()
        .route("/hop", axum::routing::post(hop))
        .with_state(blok.clone());
    tokio::spawn(async move { axum::serve(outside_listener, outside_app).await });
    blok
}

async fn get(url: String) -> Value {
    let res = reqwest::get(url).await.unwrap();
    assert!(res.status().is_success(), "{}", res.status());
    res.json().await.unwrap()
}

async fn run_of(blok: &str, workflow: &str) -> String {
    let runs = get(format!("{blok}/__blok/api/runs?workflow={workflow}")).await;
    runs["runs"][0]["runId"].as_str().unwrap().to_owned()
}

/// The spans Studio shows for `run_id`, by span id, checked to form one tree.
async fn trace_of(blok: &str, run_id: &str) -> HashMap<String, Value> {
    let answer = get(format!("{blok}/__blok/api/runs/{run_id}/spans")).await;
    let spans: HashMap<String, Value> = answer["trace"]["spans"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| (s["spanId"].as_str().unwrap().to_owned(), s.clone()))
        .collect();
    let parent = |s: &Value| s["parentSpanId"].as_str().map(str::to_owned);
    let roots: Vec<&Value> = spans
        .values()
        .filter(|s| parent(s).is_none_or(|p| !spans.contains_key(&p)))
        .collect();
    assert_eq!(roots.len(), 1, "one root: {roots:#?}");
    // Every span reaches the root by its parents.
    for span in spans.values() {
        let mut seen = HashSet::new();
        let mut at = span.clone();
        while let Some(p) = parent(&at).filter(|p| spans.contains_key(p)) {
            assert!(seen.insert(p.clone()), "a cycle at {p}");
            at = spans[&p].clone();
        }
        assert_eq!(at, *roots[0]);
    }
    spans
}

#[tokio::test]
async fn a_trace_through_an_outside_service_is_one_tree_in_studio() {
    let blok = start().await;
    let res = reqwest::Client::new()
        .post(format!("{blok}/a"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert!(res.status().is_success(), "{}", res.status());
    let run_a = run_of(&blok, "workflows/a@1").await;
    let run_b = run_of(&blok, "workflows/b@1").await;
    let spans = trace_of(&blok, &run_a).await;
    let find = |kind: &str, run: Option<&str>| -> Value {
        spans
            .values()
            .find(|s| s["kind"] == kind && run.is_none_or(|r| s["runId"] == r))
            .cloned()
            .unwrap_or_else(|| panic!("no {kind} span of {run:?}: {spans:#?}"))
    };
    let (a, a_step) = (find("run", Some(&run_a)), find("step", Some(&run_a)));
    let (b, b_step) = (find("run", Some(&run_b)), find("step", Some(&run_b)));
    let outside = find("external", None);
    assert_eq!(spans.len(), 5, "{spans:#?}");
    assert_eq!(outside["external"], true);
    assert_eq!(outside["service"], "inventory");
    assert_eq!(outside["spanId"], OUTSIDE_SPAN);
    assert_eq!(a_step["parentSpanId"], a["spanId"]);
    assert_eq!(outside["parentSpanId"], a["spanId"], "under A's execution");
    assert_eq!(b["parentSpanId"], OUTSIDE_SPAN, "B under the outside span");
    assert_eq!(b_step["parentSpanId"], b["spanId"]);
    assert!(a["parentSpanId"].is_null(), "A started the trace");
    // B's run view shows the same trace.
    let from_b = trace_of(&blok, &run_b).await;
    assert_eq!(
        from_b.keys().collect::<HashSet<_>>(),
        spans.keys().collect::<HashSet<_>>()
    );
}
