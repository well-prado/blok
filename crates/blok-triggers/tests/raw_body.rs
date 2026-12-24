//! BLOK-142: a webhook route reads the exact bytes it was sent as `${request.rawBody}`, so a step
//! can check the sender's signature over them; a JSON or form body is still parsed into
//! `${request.body}`. A body that is not UTF-8 text is refused with 400 on such a route.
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

const HOOK: &str = "workflows/hook@1";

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
        "id": "test/echo@1",
        "input": { "type": "object", "properties": { "raw": { "type": "string" }, "from": { "type": ["string", "array"] } },
                   "required": ["raw"], "additionalProperties": false },
        "output": { "type": "object", "properties": { "raw": { "type": "string" }, "from": { "type": ["string", "array"] } },
                    "additionalProperties": false }
    }))
    .unwrap()
}

fn app() -> Router {
    let wf: Workflow = serde_json::from_value(json!({
        "name": "hook",
        "trigger": { "http": { "method": "POST", "path": "/hook" } },
        "steps": [{ "name": "seen", "node": "test/echo@1",
                    "inputs": { "raw": "${request.rawBody}", "from": "${request.body.From}" } }],
        "result": "${seen}"
    }))
    .unwrap();
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(Echo(echo())))
        .workflow(HOOK, wf.clone())
        .build()
        .unwrap();
    let binding = http_binding(HOOK, &wf, &BTreeMap::new()).unwrap().unwrap();
    build_http_router(vec![binding], &Arc::new(engine), &AxumHttpConfig::default())
}

async fn post(content_type: &str, body: Vec<u8>) -> (u16, Value) {
    let req = Request::builder()
        .method("POST")
        .uri("/hook")
        .header("content-type", content_type)
        .body(Body::from(body))
        .unwrap();
    let res = app().oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn a_form_webhook_reads_its_exact_bytes_and_its_parsed_fields() {
    // Twilio posts application/x-www-form-urlencoded: the fields are parsed, the bytes kept.
    let form = "From=%2B15551234567&Body=hi+there&To=%2B15550000000";
    let (status, out) = post("application/x-www-form-urlencoded", form.into()).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(out, json!({ "raw": form, "from": "+15551234567" }));
}

#[tokio::test]
async fn a_form_field_sent_twice_is_a_list_and_sent_once_a_text() {
    let types = [
        ("From=A&From=B%26C&From=", json!(["A", "B&C", ""])),
        ("From=A", json!("A")),
    ];
    for (form, from) in types {
        let (status, out) = post("application/x-www-form-urlencoded", form.into()).await;
        assert_eq!(status, 200, "{out}");
        assert_eq!(out["from"], from, "{form}");
    }
    let part =
        |v: &str| format!("--b\r\nContent-Disposition: form-data; name=\"From\"\r\n\r\n{v}\r\n");
    let form = format!("{}{}--b--\r\n", part("A"), part("B"));
    let (status, out) = post("multipart/form-data; boundary=b", form.into()).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["from"], json!(["A", "B"]));
}

#[tokio::test]
async fn a_json_webhook_reads_the_bytes_it_was_signed_over_not_a_reserialization() {
    let sent = "{\"From\":  \"gh\",\n  \"zeta\": 1, \"alpha\": 2.50}";
    let (status, out) = post("application/json", sent.into()).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(out, json!({ "raw": sent, "from": "gh" }));
}

#[tokio::test]
async fn a_body_that_is_not_utf8_is_refused_before_the_run() {
    let (status, out) = post("application/octet-stream", vec![0xff, 0xfe, 0x00, 0x41]).await;
    assert_eq!(status, 400, "{out}");
    assert_eq!(out["error"], "invalid_request");
    assert!(
        out["message"].as_str().unwrap().contains("rawBody"),
        "{out}"
    );
}

#[test]
fn the_checker_knows_request_raw_body_is_text() {
    let problems = |input: &str, read: &str| {
        let contract: NodeContract = serde_json::from_value(json!({
            "id": "test/n@1", "input": { "type": "object", "properties": { "n": { "type": "integer" }, "s": { "type": "string" } }, "required": [input] },
            "output": { "type": "object" }
        }))
        .unwrap();
        let wf: Workflow = serde_json::from_value(json!({
            "name": "w", "trigger": { "http": { "method": "POST", "path": "/w" } },
            "steps": [{ "name": "a", "node": "test/n@1", "inputs": { input: read } }]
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
    assert_eq!(problems("s", "${request.rawBody}"), "");
    let as_number = problems("n", "${request.rawBody}");
    assert!(
        as_number.contains("exact bytes of the body as text, and integer is needed"),
        "{as_number}"
    );
    let into = problems("s", "${request.rawBody.event}");
    assert!(into.contains("reads into ${request.rawBody}"), "{into}");
}
