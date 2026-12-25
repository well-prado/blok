//! BLOK-386: a route with `refused` hands each request the host refused before its workflow ran to
//! another workflow, and the caller's answer stays as it was.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use blok_domain::{BlokError, ErrorCategory, NodeContract, Principal, Workflow};
use blok_engine::{EngineBuilder, NodeContext, NodeHandler};
use blok_http::{Authenticator, HttpRequest, http_binding};
use blok_triggers::{AxumHttpConfig, build_http_router};
use serde_json::{Value, json};
use tower::ServiceExt;

/// Remembers what it was told, and fails when told of the body `"broken"`.
struct Remember {
    contract: NodeContract,
    told: Arc<Mutex<Vec<Value>>>,
}

#[async_trait]
impl NodeHandler for Remember {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        let broken = input["request"]["body"]["name"] == json!(["broken"]);
        self.told.lock().unwrap().push(input);
        if broken {
            let category = ErrorCategory::Data;
            return Err(BlokError::new("full", "No room.", "test/keep@1", category));
        }
        Ok(json!({}))
    }
}

struct AnyToken;

#[async_trait]
impl Authenticator for AnyToken {
    async fn authenticate(&self, req: &HttpRequest) -> Option<Principal> {
        let token = req.headers.get("authorization")?.first()?.to_owned();
        serde_json::from_value(json!({ "subject": token, "roles": [], "scopes": [] })).ok()
    }
}

struct App {
    router: Router,
    told: Arc<Mutex<Vec<Value>>>,
}

fn app() -> App {
    let route = json!({
        "name": "orders", "result": { "$http": { "status": 409, "body": { "error": "taken" } } },
        "steps": [{ "name": "s", "node": "data/map@1", "inputs": { "value": 1 } }],
        "trigger": { "http": {
            "method": "POST", "path": "/shops/:id/orders", "auth": { "mode": "required" },
            "rateLimit": { "limit": 5, "per": "1h" },
            "body": { "type": "object", "properties": { "name": { "type": "string" } }, "required": ["name"] },
            "errorBody": { "body": { "why": "${code}" } },
            "refused": { "run": "workflows/refused@1" }
        } }
    });
    let hook = json!({
        "name": "refused",
        "steps": [{ "name": "k", "node": "test/keep@1", "inputs": {
            "request": "${request.body}", "shop": "${request.params.id}", "caller": "${auth.subject}"
        } }]
    });
    let route: Workflow = serde_json::from_value(route).unwrap();
    let contract = json!({
        "id": "test/keep@1", "input": { "type": "object" }, "output": { "type": "object" },
        "errors": ["full"]
    });
    let told = Arc::new(Mutex::new(Vec::new()));
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(Remember {
            contract: serde_json::from_value(contract).unwrap(),
            told: Arc::clone(&told),
        }))
        .workflow("workflows/orders@1", route.clone())
        .workflow("workflows/refused@1", serde_json::from_value(hook).unwrap())
        .build()
        .unwrap();
    let binding = http_binding("workflows/orders@1", &route, &BTreeMap::new());
    let config = AxumHttpConfig {
        authenticator: Some(Arc::new(AnyToken)),
        ..AxumHttpConfig::default()
    };
    App {
        router: build_http_router(vec![binding.unwrap().unwrap()], &Arc::new(engine), &config),
        told,
    }
}

async fn send(app: &App, token: Option<&str>, body: &str) -> (u16, Value) {
    let mut request = Request::post("/shops/7/orders").header("content-type", "application/json");
    if let Some(token) = token {
        request = request.header("authorization", token);
    }
    let request = request.body(Body::from(body.to_owned())).unwrap();
    let answer = app.router.clone().oneshot(request).await.unwrap();
    let status = answer.status().as_u16();
    let bytes = to_bytes(answer.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn a_refused_request_is_told_with_its_answer_and_its_body() {
    let app = app();
    let (status, answer) = send(&app, Some("ana"), r#"{"name":3}"#).await;
    assert_eq!(
        (status, &answer),
        (422, &json!({ "why": "invalid_request" }))
    );
    let (status, _) = send(&app, None, r#"{"name":"ok"}"#).await;
    assert_eq!(status, 401);
    let told = app.told.lock().unwrap().clone();
    assert_eq!(
        told,
        [
            json!({ "shop": "7", "caller": "ana", "request": {
                "status": 422, "code": "invalid_request", "answer": answer, "body": { "name": 3 }
            } }),
            json!({ "shop": "7", "caller": null, "request": {
                "status": 401, "code": "unauthenticated", "answer": { "why": "unauthenticated" },
                "body": { "name": "ok" }
            } }),
        ]
    );
}

#[tokio::test]
async fn a_hook_that_fails_an_answer_of_the_workflow_and_a_limit_leave_the_answer_alone() {
    let app = app();
    let (status, answer) = send(&app, Some("ana"), r#"{"name":["broken"]}"#).await;
    assert_eq!((status, answer), (422, json!({ "why": "invalid_request" })));
    assert_eq!(app.told.lock().unwrap().len(), 1);
    // The workflow's own refusal: it ran, so it had its chance to keep the request.
    let (status, answer) = send(&app, Some("ana"), r#"{"name":"ok"}"#).await;
    assert_eq!((status, answer), (409, json!({ "error": "taken" })));
    for _ in 0..3 {
        send(&app, Some("ana"), r#"{"name":"ok"}"#).await;
    }
    let (status, _) = send(&app, Some("ana"), r#"{"name":3}"#).await;
    assert_eq!(status, 429);
    assert_eq!(app.told.lock().unwrap().len(), 1);
}
