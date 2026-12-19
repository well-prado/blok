//! CORE-41: on an `auth: optional` route a caller with no principal reads `${auth}` as null, and
//! each of its fields as null, so `${auth.subject} == null` tells an anonymous caller apart
//! (it used to fail the run with `workflow_ref`).
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, NodeContract, Principal, Workflow};
use blok_engine::{CallOptions, Engine, EngineBuilder, NodeContext, NodeHandler};
use serde_json::{Value, json};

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

fn echo() -> Arc<Echo> {
    Arc::new(Echo(
        serde_json::from_value(json!({
            "id": "test/echo@1",
            "input": { "type": "object" },
            "output": { "type": "object" }
        }))
        .unwrap(),
    ))
}

fn workflow() -> Workflow {
    serde_json::from_value(json!({
        "name": "greet", "version": "1.0.0",
        "trigger": { "http": { "method": "GET", "path": "/greet", "auth": { "mode": "optional" } } },
        "steps": [
            { "name": "guest", "node": "test/echo@1", "if": "${auth.subject} == null",
              "inputs": { "who": "guest", "auth": "${auth}" } },
            { "name": "member", "node": "test/echo@1", "if": "${auth.subject} != null",
              "inputs": { "who": "${auth.subject}" } }
        ],
        "result": { "guest": "${guest.who}", "member": "${member.who}" }
    }))
    .unwrap()
}

fn engine() -> Engine {
    let (engine, _) = EngineBuilder::new()
        .node(echo())
        .workflow("workflows/greet@1", workflow())
        .build()
        .unwrap();
    engine
}

#[tokio::test]
async fn an_anonymous_caller_reads_auth_as_null() {
    let out = engine().call("workflows/greet@1", json!({})).await.unwrap();
    assert_eq!(out, json!({ "guest": "guest" }));
}

#[tokio::test]
async fn a_signed_in_caller_reads_its_principal() {
    let principal = Principal {
        subject: "usr_1".to_owned(),
        tenant_id: None,
        roles: Vec::new(),
        scopes: Vec::new(),
        claims: std::collections::BTreeMap::new(),
    };
    let options = CallOptions {
        auth: Some(principal),
        ..CallOptions::default()
    };
    let out = engine()
        .call_with_options("workflows/greet@1", json!({}), options)
        .await
        .unwrap();
    assert_eq!(out, json!({ "member": "usr_1" }));
}
