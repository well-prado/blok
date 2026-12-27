//! BLOK-276: with `errorBody`, every error the host writes on a route has the shape the app chose
//! (a step's, the body schema's, auth's, the rate limit's, an oversized body's), and an answer the
//! workflow itself gives keeps its own.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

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

/// Fails with `not_found`, or answers a 409 of its own when asked to.
struct Find(NodeContract);

#[async_trait]
impl NodeHandler for Find {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        if input["name"] == "own" {
            let body = json!({ "error": "taken", "message": "The app's words" });
            return Ok(json!({ "$http": { "status": 409, "body": body } }));
        }
        let message = "Organization not found";
        Err(BlokError::new(
            "not_found",
            message,
            "org/find@1",
            ErrorCategory::NotFound,
        ))
    }
}

/// The app's own check of a token (`auth.verify`), which says why it refuses one.
struct Verify(NodeContract);

#[async_trait]
impl NodeHandler for Verify {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, _input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        let message = "Invalid API key";
        Err(BlokError::new(
            "bad_key",
            message,
            "keys/verify@1",
            ErrorCategory::Permission,
        ))
    }
}

/// Signs in whoever sends a token, but for "Bearer unknown".
struct AnyToken;

#[async_trait]
impl Authenticator for AnyToken {
    async fn authenticate(&self, req: &HttpRequest) -> Option<Principal> {
        let token = req.headers.get("authorization")?.first()?.to_owned();
        if token == "Bearer unknown" {
            return None;
        }
        serde_json::from_value(json!({ "subject": token, "roles": [], "scopes": [] })).ok()
    }
}

fn app(error_body: &Value) -> Router {
    let contract = json!({
        "id": "org/find@1", "input": { "type": "object" }, "output": { "type": "object" },
        "errors": ["not_found"]
    });
    let mut http = json!({
        "method": "POST", "path": "/api/v1/orgs", "auth": { "mode": "required", "verify": "keys/verify@1" },
        "errors": { "not_found": 404 }, "rateLimit": { "limit": 4, "per": "1h" }, "maxBodyBytes": 40,
        "body": { "type": "object", "properties": { "name": { "type": "string" } }, "required": ["name"] }
    });
    if !error_body.is_null() {
        http["errorBody"] = error_body.clone();
    }
    let wf: Workflow = serde_json::from_value(json!({
        "name": "orgs", "trigger": { "http": http },
        "steps": [{ "name": "org", "node": "org/find@1", "inputs": { "name": "${request.body.name}" } }],
        "result": "${org}"
    }))
    .unwrap();
    let verify = json!({
        "id": "keys/verify@1", "input": { "type": "object" }, "errors": ["bad_key"],
        "output": { "type": "object", "properties": { "subject": { "type": "string" } }, "required": ["subject"] }
    });
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(Verify(serde_json::from_value(verify).unwrap())))
        .node(Arc::new(Find(serde_json::from_value(contract).unwrap())))
        .workflow("workflows/orgs@1", wf.clone())
        .build()
        .unwrap();
    let binding = http_binding("workflows/orgs@1", &wf, &BTreeMap::new())
        .unwrap()
        .unwrap();
    let config = AxumHttpConfig {
        authenticator: Some(Arc::new(AnyToken)),
        ..AxumHttpConfig::default()
    };
    build_http_router(vec![binding], &Arc::new(engine), &config)
}

async fn post(app: &Router, token: bool, body: &str) -> (u16, Value) {
    post_as(app, token.then_some("Bearer t"), body).await
}

async fn post_as(app: &Router, token: Option<&str>, body: &str) -> (u16, Value) {
    let mut req = Request::builder().method("POST").uri("/api/v1/orgs");
    if let Some(token) = token {
        req = req.header("authorization", token);
    }
    let req = req
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn every_error_the_host_writes_has_the_shape_the_app_chose() {
    let app = app(&json!({
        "body": { "error": "${message}" },
        "codes": {
            "unauthenticated": { "body": { "error": "Invalid or Missing API key" } },
            "invalid_request": { "status": 400, "body": { "error": "Body Error", "details": "${fields}" } },
            "rate_limited": { "body": { "title": "Rate Limit Exceeded", "status": "${status}", "error": "${message}" } }
        }
    }));
    assert_eq!(
        post(&app, false, r#"{"name":"a"}"#).await,
        (401, json!({ "error": "Invalid or Missing API key" }))
    );
    assert_eq!(
        post(&app, true, r#"{"name":"a"}"#).await,
        (404, json!({ "error": "Organization not found" }))
    );
    let (status, out) = post(&app, true, "{}").await;
    assert_eq!((status, &out["error"]), (400, &json!("Body Error")));
    assert!(out["details"]["name"].is_string(), "{out}");
    // An answer of the workflow's own, error-shaped as it is, is not touched.
    assert_eq!(
        post(&app, true, r#"{"name":"own"}"#).await,
        (
            409,
            json!({ "error": "taken", "message": "The app's words" })
        )
    );
    let long = format!("{{\"name\":\"{}\"}}", "x".repeat(40));
    let (status, out) = post(&app, true, &long).await;
    assert_eq!(status, 413);
    assert!(out["error"].as_str().unwrap().contains("40 bytes"), "{out}");

    assert_eq!(post(&app, true, "{}").await.0, 400);
    let (status, out) = post(&app, true, "{}").await;
    assert_eq!(
        (status, &out["title"], &out["status"]),
        (429, &json!("Rate Limit Exceeded"), &json!(429))
    );
}

/// BLOK-636: what a browser opens gets a page, or is sent on.
#[tokio::test]
async fn a_text_goes_out_without_quotes_and_an_error_may_send_the_browser_on() {
    let app = app(&json!({
        "contentType": "text/html; charset=utf-8", "body": "<p>Não: ${message}</p>",
        "codes": { "unauthenticated": {
            "status": 303, "headers": { "location": "/login?why=${code}&returnTo=${path}" }
        } }
    }));
    let send = |token: bool| {
        let mut req = Request::builder().method("POST").uri("/api/v1/orgs?a=1");
        if token {
            req = req.header("authorization", "Bearer t");
        }
        let req = req.header("content-type", "application/json");
        app.clone()
            .oneshot(req.body(Body::from(r#"{"name":"a"}"#)).unwrap())
    };
    let res = send(true).await.unwrap();
    assert_eq!(res.status(), 404);
    let kinds: Vec<_> = res.headers().get_all("content-type").iter().collect();
    assert_eq!(kinds, ["text/html; charset=utf-8"]);
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    assert_eq!(bytes, "<p>Não: Organization not found</p>".as_bytes());

    let res = send(false).await.unwrap();
    assert_eq!(res.status(), 303);
    let to = "/login?why=unauthenticated&returnTo=%2Fapi%2Fv1%2Forgs%3Fa%3D1";
    assert_eq!(res.headers()["location"], to);
}

#[tokio::test]
async fn without_it_an_error_is_code_and_message() {
    let (status, out) = post(&app(&Value::Null), true, r#"{"name":"a"}"#).await;
    assert_eq!(
        (status, &out["error"], &out["message"]),
        (404, &json!("not_found"), &json!("Organization not found"))
    );
}

#[tokio::test]
async fn a_body_that_is_not_json_and_a_refused_key_say_what_they_are() {
    let shaped = app(&json!({
        "body": { "error": "${message}" },
        "codes": { "invalid_json": { "status": 400, "body": { "error": "Invalid JSON" } } }
    }));
    let not_json = (400, json!({ "error": "Invalid JSON" }));
    assert_eq!(post(&shaped, true, "{\"name\":").await, not_json);
    // JSON of the wrong kind is the schema's to refuse, with its own status.
    assert_eq!(post(&shaped, true, "\"text\"").await.0, 422);
    assert_eq!(
        post_as(&shaped, Some("Bearer unknown"), "{}").await,
        (401, json!({ "error": "Invalid API key" }))
    );

    // Without `errorBody` neither shows: the answers are the ones of before.
    let plain = app(&Value::Null);
    let (status, out) = post(&plain, true, "{\"name\":").await;
    assert_eq!((status, &out["error"]), (422, &json!("invalid_request")));
    let (status, out) = post_as(&plain, Some("Bearer unknown"), "{}").await;
    assert_eq!(
        (status, &out["error"], &out["message"]),
        (
            401,
            &json!("unauthenticated"),
            &json!("The credential was refused.")
        )
    );
}

#[tokio::test]
async fn an_error_carries_the_headers_its_code_names() {
    let app = app(&json!({
        "body": { "error": "${message}" },
        "headers": { "x-code": "${code}" },
        "codes": { "not_found": { "headers": { "x-should-retry": "false", "cache-control": "no-store" } } }
    }));
    let ask = |body: &'static str| {
        Request::builder()
            .method("POST")
            .uri("/api/v1/orgs")
            .header("authorization", "Bearer t")
            .header("content-type", "application/json")
            .body(Body::from(body))
            .unwrap()
    };
    let refused = app.clone().oneshot(ask(r#"{"name":"a"}"#)).await.unwrap();
    assert_eq!(refused.status(), 404);
    assert_eq!(refused.headers()["x-should-retry"], "false");
    assert_eq!(refused.headers()["cache-control"], "no-store");
    assert_eq!(refused.headers()["x-code"], "not_found");
    assert_eq!(refused.headers()["content-type"], "application/json");

    let other = app.clone().oneshot(ask("{}")).await.unwrap();
    assert_eq!(other.headers()["x-code"], "invalid_request");
    assert!(!other.headers().contains_key("x-should-retry"));
    // The workflow's own answer is not an error of the host's.
    let own = app.oneshot(ask(r#"{"name":"own"}"#)).await.unwrap();
    assert!(!own.headers().contains_key("x-code"));
}

#[tokio::test]
async fn an_error_says_when_it_was_and_which_path_was_asked_for_with_its_query() {
    let app = app(&json!({
        "body": { "statusCode": "${status}", "timestamp": "${timestamp}", "path": "${path}", "problems": "${problems}" }
    }));
    let req = Request::builder()
        .method("POST")
        .uri("/api/v1/orgs?page=2")
        .header("authorization", "Bearer t")
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status().as_u16(), 422);
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["statusCode"], 422);
    assert_eq!(body["path"], "/api/v1/orgs?page=2");
    assert_eq!(body["problems"].as_array().unwrap().len(), 1, "{body}");
    let at = body["timestamp"].as_str().unwrap();
    assert!(
        at.starts_with("20") && at.ends_with('Z') && at.len() == 24,
        "{at}"
    );
}
