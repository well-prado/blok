//! A step's `output`: what a generic node returns at this step (a query's rows), narrower than its
//! contract. References to the step are checked against it, and the node's output is validated
//! against it at run time, so the declaration is never taken on trust.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, NodeContract, Workflow};
use blok_engine::{EngineBuilder, NodeContext, NodeHandler};
use serde_json::{Value, json};

/// Returns its input's `rows`, whatever they hold: its contract only says "an object".
struct Rows(NodeContract);

#[async_trait]
impl NodeHandler for Rows {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        Ok(json!({ "rows": input["rows"] }))
    }
}

fn node(id: &str) -> Arc<Rows> {
    Arc::new(Rows(
        serde_json::from_value(json!({
            "id": id,
            "input": { "type": "object" },
            "output": { "type": "object" }
        }))
        .unwrap(),
    ))
}

fn workflow(later: &str) -> Workflow {
    serde_json::from_value(json!({
        "name": "list", "version": "1.0.0",
        "steps": [
            {
                "name": "q", "node": "db/rows@1",
                "inputs": { "rows": "${request.body.rows}" },
                "output": {
                    "type": "object", "additionalProperties": false, "required": ["rows"],
                    "properties": { "rows": { "type": "array", "items": {
                        "type": "object", "additionalProperties": false, "required": ["id"],
                        "properties": { "id": { "type": "string" } } } } }
                }
            },
            { "name": "use", "node": "db/rows@1", "inputs": { "rows": later } }
        ],
        "result": "${use}"
    }))
    .unwrap()
}

#[test]
fn references_are_checked_against_the_steps_output() {
    let problems = EngineBuilder::new()
        .node(node("db/rows@1"))
        .workflow("workflows/list@1", workflow("${q.total}"))
        .build()
        .err()
        .unwrap_or_default();
    assert!(
        problems
            .iter()
            .any(|p| p.contains("\"q\" has no field \"total\"")),
        "{problems:?}"
    );
}

#[tokio::test]
async fn the_nodes_output_is_validated_against_the_steps_output() {
    let (engine, _) = EngineBuilder::new()
        .node(node("db/rows@1"))
        .workflow("workflows/list@1", workflow("${q.rows}"))
        .build()
        .unwrap();
    let ok = engine
        .call(
            "workflows/list@1",
            json!({ "body": { "rows": [{ "id": "a" }] } }),
        )
        .await
        .unwrap();
    assert_eq!(ok, json!({ "rows": [{ "id": "a" }] }));

    let err = engine
        .call(
            "workflows/list@1",
            json!({ "body": { "rows": [{ "id": 5 }] } }),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "invalid_output", "{}", err.message);
}
