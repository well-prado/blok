//! CORE-37: a workflow reads the caller's address as `${request.ip}`: the peer, or behind a proxy
//! on a private network the entry it added to `X-Forwarded-For`, picked as `rateLimit` picks it.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::Request;
use blok_domain::{BlokError, NodeContract, Workflow};
use blok_engine::{EngineBuilder, NodeContext, NodeHandler};
use blok_http::http_binding;
use blok_triggers::{AxumHttpConfig, build_http_router};
use serde_json::{Value, json};
use tower::ServiceExt;

const WHO: &str = "workflows/who@1";

struct Echo(NodeContract);

#[async_trait]
impl NodeHandler for Echo {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        Ok(input)
    }
}

fn app() -> Router {
    let echo: NodeContract = serde_json::from_value(json!({
        "id": "test/echo@1",
        "input": { "type": "object", "properties": { "ip": { "type": "string" } },
                   "required": ["ip"], "additionalProperties": false },
        "output": { "type": "object", "properties": { "ip": { "type": "string" } },
                    "additionalProperties": false }
    }))
    .unwrap();
    let wf: Workflow = serde_json::from_value(json!({
        "name": "who",
        "trigger": { "http": { "method": "GET", "path": "/who" } },
        "steps": [{ "name": "seen", "node": "test/echo@1", "inputs": { "ip": "${request.ip}" } }],
        "result": "${seen}"
    }))
    .unwrap();
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(Echo(echo)))
        .workflow(WHO, wf.clone())
        .build()
        .unwrap();
    let binding = http_binding(WHO, &wf, &BTreeMap::new()).unwrap().unwrap();
    build_http_router(vec![binding], &Arc::new(engine), &AxumHttpConfig::default())
}

async fn seen_from(peer: &str, forwarded: &[&str]) -> Value {
    let mut req = Request::builder().method("GET").uri("/who");
    for line in forwarded {
        req = req.header("x-forwarded-for", *line);
    }
    let mut req = req.body(Body::empty()).unwrap();
    let addr: SocketAddr = peer.parse().unwrap();
    req.extensions_mut().insert(ConnectInfo(addr));
    let res = app().oneshot(req).await.unwrap();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn a_workflow_reads_the_callers_address() {
    // A direct caller: its own address, whatever header it sends.
    let direct = seen_from("203.0.113.9:40000", &["1.1.1.1"]).await;
    assert_eq!(direct, json!({ "ip": "203.0.113.9" }));
    // Behind a load balancer: the entry it added, its own line, with the port dropped.
    let proxied = seen_from("10.0.0.2:40000", &["6.6.6.6", "198.51.100.7:51234"]).await;
    assert_eq!(proxied, json!({ "ip": "198.51.100.7" }));
    // An IPv6 caller is read whole, not cut to the /64 the rate limiter counts.
    let v6 = seen_from("[2001:db8:1:2::9]:443", &[]).await;
    assert_eq!(v6, json!({ "ip": "2001:db8:1:2::9" }));
}

#[test]
fn the_checker_knows_request_ip_is_text_from_an_http_route() {
    let problems = |trigger: Value, input: &str| {
        let contract: NodeContract = serde_json::from_value(json!({
            "id": "test/n@1", "input": { "type": "object", "properties": { "n": { "type": "integer" }, "s": { "type": "string" } }, "required": [input] },
            "output": { "type": "object" }
        }))
        .unwrap();
        let wf: Workflow = serde_json::from_value(json!({
            "name": "w", "trigger": trigger,
            "steps": [{ "name": "a", "node": "test/n@1", "inputs": { input: "${request.ip}" } }]
        }))
        .unwrap();
        EngineBuilder::new()
            .node(Arc::new(Echo(contract)))
            .workflow("workflows/w@1", wf)
            .build()
            .err()
            .unwrap_or_default()
            .join(" | ")
    };
    let http = json!({ "http": { "method": "GET", "path": "/w" } });
    assert_eq!(problems(http.clone(), "s"), "");
    assert!(problems(http, "n").contains("caller's address as text, and integer is needed"));
    let cron = json!({ "cron": { "schedule": "0 * * * *" } });
    let cron_problems = problems(cron, "s");
    assert!(
        cron_problems.contains("needs ${request.ip}"),
        "{cron_problems}"
    );
}

/// BLOK-278: `outer` calls `middle`, which calls `inner`, the only one that reads the address.
#[tokio::test]
async fn a_called_workflow_reads_the_address_of_the_routes_caller() {
    let echo: NodeContract = serde_json::from_value(json!({
        "id": "test/echo@1", "output": { "type": "object" },
        "input": { "type": "object", "properties": { "ip": { "type": "string" } }, "required": ["ip"] }
    }))
    .unwrap();
    let calls = |name: &str, node: &str, inputs: Value, trigger: Value| -> Workflow {
        serde_json::from_value(json!({
            "name": name, "trigger": trigger,
            "steps": [{ "name": "s", "node": node, "inputs": inputs }], "result": "${s}"
        }))
        .unwrap()
    };
    let build = |trigger: Value, inner: Value| {
        let all = [
            (
                "workflows/outer@1",
                calls("outer", "workflows/middle@1", json!({}), trigger),
            ),
            (
                "workflows/middle@1",
                calls("middle", "workflows/inner@1", json!({}), Value::Null),
            ),
            (
                "workflows/inner@1",
                calls("inner", "test/echo@1", inner, Value::Null),
            ),
        ];
        let mut builder = EngineBuilder::new().node(Arc::new(Echo(echo.clone())));
        for (id, wf) in &all {
            builder = builder.workflow(*id, wf.clone());
        }
        (all, builder.build().map(|(engine, _)| engine))
    };
    let route = json!({ "http": { "method": "GET", "path": "/who" } });
    let (all, engine) = build(route.clone(), json!({ "ip": "${request.ip}" }));
    let by_id = all.iter().map(|(id, wf)| (*id, wf)).collect();
    let binding = http_binding(all[0].0, &all[0].1, &BTreeMap::new())
        .unwrap()
        .unwrap();
    let app = build_http_router(
        vec![binding.reading_for(&by_id)],
        &Arc::new(engine.unwrap()),
        &AxumHttpConfig::default(),
    );
    let mut req = Request::builder().uri("/who").body(Body::empty()).unwrap();
    let addr: SocketAddr = "203.0.113.9:1".parse().unwrap();
    req.extensions_mut().insert(ConnectInfo(addr));
    let res = app.oneshot(req).await.unwrap();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body, json!({ "ip": "203.0.113.9" }));

    let refused = |trigger: Value, inner: Value| build(trigger, inner).1.err().unwrap().join(" | ");
    let cron = json!({ "cron": { "schedule": "0 * * * *" } });
    let why = refused(cron, json!({ "ip": "${request.ip}" }));
    assert!(
        why.contains("only an http route has a caller's address"),
        "{why}"
    );
    let why = refused(route, json!({ "ip": "${request.params.id}" }));
    assert!(why.contains("reads ${request.params}"), "{why}");
}

/// BLOK-337: a route with aliases or a `*` reads which path was asked for, without its query.
#[tokio::test]
async fn a_workflow_reads_the_path_it_was_asked_by() {
    let echo: NodeContract = serde_json::from_value(json!({
        "id": "test/echo@1", "output": { "type": "object" },
        "input": { "type": "object", "properties": { "ip": { "type": "string" } } }
    }))
    .unwrap();
    let wf: Workflow = serde_json::from_value(json!({
        "name": "who",
        "trigger": { "http": { "method": "GET", "path": "/v1/orders/:id",
            "aliases": [{ "path": "/old/:id" }] } },
        "steps": [{ "name": "s", "node": "test/echo@1", "inputs": { "ip": "${request.path}" } }],
        "result": "${s}"
    }))
    .unwrap();
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(Echo(echo)))
        .workflow(WHO, wf.clone())
        .build()
        .unwrap();
    let binding = http_binding(WHO, &wf, &BTreeMap::new()).unwrap().unwrap();
    let app = build_http_router(vec![binding], &Arc::new(engine), &AxumHttpConfig::default());
    for (uri, path) in [
        ("/v1/orders/7?page=2", "/v1/orders/7"),
        ("/old/a%20b", "/old/a%20b"),
    ] {
        let req = Request::builder().uri(uri).body(Body::empty()).unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
        let seen: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(seen, json!({ "ip": path }));
    }
}

/// BLOK-343: a provider signs the address it calls as it wrote it; parsed, order, encoding and
/// repeats are gone.
#[tokio::test]
async fn a_workflow_reads_the_query_as_it_was_written() {
    let echo: NodeContract = serde_json::from_value(json!({
        "id": "test/echo@1", "output": { "type": "object" },
        "input": { "type": "object", "properties": { "ip": { "type": "string" } } }
    }))
    .unwrap();
    let wf: Workflow = serde_json::from_value(json!({
        "name": "who",
        "trigger": { "http": { "method": "GET", "path": "/hook" } },
        "steps": [{ "name": "s", "node": "test/echo@1",
            "inputs": { "ip": "${request.path}?${request.rawQuery}" } }],
        "result": "${s}"
    }))
    .unwrap();
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(Echo(echo)))
        .workflow(WHO, wf.clone())
        .build()
        .unwrap();
    let binding = http_binding(WHO, &wf, &BTreeMap::new()).unwrap().unwrap();
    let app = build_http_router(vec![binding], &Arc::new(engine), &AxumHttpConfig::default());
    for (uri, seen) in [
        ("/hook?b=2&a=%7e+x&b=1&&c", "/hook?b=2&a=%7e+x&b=1&&c"),
        ("/hook?u=/a?b=c", "/hook?u=/a?b=c"),
        ("/hook", "/hook?"),
    ] {
        let req = Request::builder().uri(uri).body(Body::empty()).unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
        let got: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(got, json!({ "ip": seen }));
    }
}
