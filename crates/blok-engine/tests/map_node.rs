//! `data/map@1`: reshapes values with `${}` (with `each`, one object per item), and later steps
//! are checked against the fields it builds.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, NodeContract, Workflow};
use blok_engine::{EngineBuilder, NodeContext, NodeHandler};
use serde_json::{Value, json};

/// Lists two orders.
struct Orders(NodeContract);

#[async_trait]
impl NodeHandler for Orders {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, _input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        Ok(json!({ "rows": [{ "id": "a", "cents": 150 }, { "id": "b", "cents": 990 }] }))
    }
}

fn orders() -> Arc<Orders> {
    Arc::new(Orders(
        serde_json::from_value(json!({
            "id": "shop/orders@1",
            "input": { "type": "object" },
            "output": { "type": "object", "additionalProperties": false, "required": ["rows"],
                "properties": { "rows": { "type": "array", "items": {
                    "type": "object", "additionalProperties": false, "required": ["id", "cents"],
                    "properties": { "id": { "type": "string" }, "cents": { "type": "integer" } } } } } }
        }))
        .unwrap(),
    ))
}

fn workflow(result: &str) -> Workflow {
    serde_json::from_value(json!({
        "name": "list", "version": "1.0.0",
        "steps": [
            { "name": "q", "node": "shop/orders@1" },
            { "name": "lines", "node": "data/map@1", "each": "${q.rows}",
              "inputs": { "ref": "${item.id}", "cents": "${item.cents}", "kind": "order" } },
            { "name": "first", "node": "data/map@1", "inputs": { "ref": "${q.rows}", "count": 2 } }
        ],
        "result": { "lines": "${lines}", "first": result }
    }))
    .unwrap()
}

#[tokio::test]
async fn a_map_reshapes_each_item_with_templates() {
    let (engine, _) = EngineBuilder::new()
        .node(orders())
        .workflow("workflows/list@1", workflow("${first.count}"))
        .build()
        .unwrap();
    let out = engine.call("workflows/list@1", json!({})).await.unwrap();
    assert_eq!(
        out,
        json!({
            "lines": [
                { "ref": "a", "cents": 150, "kind": "order" },
                { "ref": "b", "cents": 990, "kind": "order" }
            ],
            "first": 2
        })
    );
}

#[test]
fn a_field_the_map_does_not_build_is_caught_before_any_run() {
    let problems = EngineBuilder::new()
        .node(orders())
        .workflow("workflows/list@1", workflow("${first.cuont}"))
        .build()
        .err()
        .unwrap_or_default();
    assert!(
        problems
            .iter()
            .any(|p| p.contains("\"first\" has no field \"cuont\"")),
        "{problems:?}"
    );
}

/// A key of an object `result` may read a step its `if` skipped (a page's deferred prop): the
/// key is left out. Anything else that reads it is refused before any run.
#[tokio::test]
async fn only_an_object_result_key_may_read_a_skipped_step() {
    let wf = |result: Value, later: Value| -> Workflow {
        serde_json::from_value(json!({
            "name": "skip", "version": "1.0.0",
            "steps": [
                { "name": "extra", "node": "data/map@1", "if": "${request.body.more}",
                  "inputs": { "n": 1 } },
                { "name": "after", "node": "data/map@1", "inputs": later }
            ],
            "result": result
        }))
        .unwrap()
    };
    let build = |w: Workflow| {
        EngineBuilder::new()
            .workflow("workflows/skip@1", w)
            .build()
            .map(|(engine, _)| engine)
    };
    let engine = build(wf(json!({ "n": "${extra.n}", "k": 2 }), json!({ "k": 1 }))).unwrap();
    let call = |more: bool| engine.call("workflows/skip@1", json!({ "body": { "more": more } }));
    assert_eq!(call(false).await.unwrap(), json!({ "k": 2 }));
    assert_eq!(call(true).await.unwrap(), json!({ "n": 1, "k": 2 }));
    for (result, later) in [
        (json!("${extra}"), json!({ "k": 1 })),
        (json!({ "k": 2 }), json!({ "n": "${extra.n}" })),
    ] {
        let Err(problems) = build(wf(result, later)) else {
            panic!("a read of a skipped step was let through");
        };
        assert!(
            problems.join("\n").contains("may not have run"),
            "{problems:?}"
        );
    }
}
