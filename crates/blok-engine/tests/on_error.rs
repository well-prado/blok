//! What `onError` reads of the error its step failed with, and that the run still fails with it.
#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, NodeContract, Workflow};
use blok_engine::{EngineBuilder, NodeContext, NodeHandler};
use serde_json::{Value, json};

struct Refused(NodeContract, bool);

#[async_trait]
impl NodeHandler for Refused {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, _input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        let err = BlokError::new("busy", "Later.", "ext/send@1", ErrorCategory::Dependency);
        Err(if self.1 {
            err.with_details(json!({ "status": 429, "body": { "why": "limit" } }))
                .with_retry_after_ms(1500)
        } else {
            err
        })
    }
}

#[derive(Clone)]
struct Seen(NodeContract, Arc<Mutex<Vec<Value>>>);

#[async_trait]
impl NodeHandler for Seen {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        self.1.lock().unwrap().push(input);
        Ok(json!({}))
    }
}

fn contract(id: &str, input: &Value) -> NodeContract {
    serde_json::from_value(json!({
        "id": id, "input": input, "output": { "type": "object" }, "errors": ["busy"]
    }))
    .unwrap()
}

/// The problems of a workflow whose `onError` passes `inputs` on, else what its step received.
async fn handled(says_more: bool, inputs: Value) -> Result<Value, Vec<String>> {
    let wf: Workflow = serde_json::from_value(json!({
        "name": "send", "version": "1.0.0",
        "steps": [{ "name": "send", "node": "ext/send@1",
            "onError": [{ "name": "note", "node": "ext/note@1", "inputs": inputs }] }],
        "result": "${send}"
    }))
    .unwrap();
    let note = json!({ "type": "object", "properties": {
        "waitMs": { "type": ["integer", "null"] }, "name": { "type": "string" },
        "code": {}, "status": {}, "why": {}, "details": {}
    } });
    let seen = Seen(contract("ext/note@1", &note), Arc::default());
    let send = Refused(
        contract("ext/send@1", &json!({ "type": "object" })),
        says_more,
    );
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(send))
        .node(Arc::new(seen.clone()))
        .workflow("workflows/send@1", wf)
        .build()?;
    let err = engine
        .call("workflows/send@1", json!({}))
        .await
        .unwrap_err();
    assert_eq!(err.code, "busy", "the run fails with the step's error");
    let read = seen.1.lock().unwrap().remove(0);
    Ok(read)
}

#[tokio::test]
async fn on_error_reads_the_wait_and_the_details_of_the_error() {
    let inputs = json!({
        "code": "${error.code}", "waitMs": "${error.retryAfterMs}",
        "status": "${error.details.status}", "why": "${error.details.body.why}"
    });
    let read = handled(true, inputs).await.unwrap();
    assert_eq!(
        read,
        json!({ "code": "busy", "waitMs": 1500, "status": 429, "why": "limit" })
    );
}

#[tokio::test]
async fn an_error_that_says_no_more_reads_as_null() {
    let inputs = json!({ "waitMs": "${error.retryAfterMs}", "details": "${error.details}" });
    let read = handled(false, inputs).await.unwrap();
    assert_eq!(read, json!({ "waitMs": null, "details": null }));
}

#[tokio::test]
async fn the_check_knows_the_fields_of_an_error() {
    for (field, says) in [("retryAfterMs", "name"), ("retryAfter", "retryAfter")] {
        let inputs = json!({ "name": format!("${{error.{field}}}") });
        let problems = handled(true, inputs).await.unwrap_err();
        assert!(problems.iter().any(|p| p.contains(says)), "{problems:?}");
    }
}
