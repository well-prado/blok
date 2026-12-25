//! BLOK-345: a route with `"accept": "application/json"` never reads a form, where an empty amount
//! counts as not sent, whichever way the form arrives.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use blok_domain::{BlokError, NodeContract, Workflow};
use blok_engine::{EngineBuilder, NodeContext, NodeHandler};
use blok_http::http_binding;
use blok_triggers::{AxumHttpConfig, build_http_router};
use serde_json::{Value, json};
use tower::ServiceExt;

const FORM: &str = "application/x-www-form-urlencoded";

/// Gives back the body its run got.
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

fn echo() -> NodeContract {
    serde_json::from_value(json!({
        "id": "test/echo@1", "input": { "type": "object" },
        "output": { "type": "object", "properties": { "body": { "type": "object" } } }
    }))
    .unwrap()
}

fn refunds(accept: Option<&str>) -> Router {
    let mut http = json!({
        "method": "POST", "path": "/refunds",
        "body": { "type": "object", "properties": { "amount": { "type": "integer", "minimum": 1 } } }
    });
    if let Some(kind) = accept {
        http["accept"] = json!(kind);
    }
    let wf: Workflow = serde_json::from_value(json!({
        "name": "refunds", "trigger": { "http": http }, "result": "${seen.body}",
        "steps": [{ "name": "seen", "node": "test/echo@1", "inputs": { "body": "${request.body}" } }]
    }))
    .unwrap();
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(Echo(echo())))
        .workflow("workflows/refunds@1", wf.clone())
        .build()
        .unwrap();
    let binding = http_binding("workflows/refunds@1", &wf, &BTreeMap::new())
        .unwrap()
        .unwrap();
    build_http_router(vec![binding], &Arc::new(engine), &AxumHttpConfig::default())
}

async fn send(app: &Router, headers: &[(&str, &str)], body: &str) -> (u16, Value) {
    let mut req = Request::builder().method("POST").uri("/refunds");
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let req = req.body(Body::from(body.to_owned())).unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

#[tokio::test]
async fn a_json_route_refuses_a_form_and_an_empty_amount() {
    let app = refunds(Some("application/json"));
    let json_type = ("content-type", "application/json; charset=utf-8");
    let multipart = "multipart/form-data; boundary=x";
    for kind in [FORM, multipart, "text/plain"] {
        let (status, out) = send(&app, &[("content-type", kind)], "amount=").await;
        assert_eq!(
            (status, &out["error"]),
            (415, &json!("unsupported_media_type")),
            "{kind}"
        );
    }
    let checks = [("precognition", "true"), ("content-type", FORM)];
    assert_eq!(send(&app, &checks, "amount=").await.0, 415);
    let empty = r#"{"amount":""}"#;
    assert_eq!(send(&app, &[json_type], empty).await.0, 422);
    assert_eq!(
        send(&app, &[json_type, ("precognition", "true")], empty)
            .await
            .0,
        422
    );
    // An Inertia form goes back to its page with the errors, and nothing ran.
    assert_ne!(
        send(&app, &[json_type, ("x-inertia", "true")], empty)
            .await
            .0,
        200
    );

    let five = (200, json!({ "amount": 5 }));
    for kind in [
        "application/json",
        "Application/JSON",
        "application/vnd.api+json",
    ] {
        assert_eq!(
            send(&app, &[("content-type", kind)], r#"{"amount":5}"#).await,
            five
        );
    }
    assert_eq!(send(&app, &[], r#"{"amount":5}"#).await, five);
    let none = (200, json!({}));
    assert_eq!(send(&app, &[("content-type", FORM)], "").await, none);
}

#[tokio::test]
async fn a_route_that_names_no_type_still_reads_forms() {
    for accept in [None, Some("*/*")] {
        let app = refunds(accept);
        let form = [("content-type", FORM)];
        assert_eq!(
            send(&app, &form, "amount=5").await,
            (200, json!({ "amount": 5 }))
        );
        assert_eq!(send(&app, &form, "amount=").await, (200, json!({})));
    }
}
