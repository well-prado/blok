//! An engine with no run journal (`blokctl run` without a database) still loads an app whose
//! workflows name the nodes that act on runs: only the step that is reached fails (BLOK-426).
#![allow(clippy::unwrap_used)]

use blok_domain::Workflow;
use blok_engine::EngineBuilder;
use serde_json::{Value, json};

fn workflow(steps: &Value) -> Workflow {
    serde_json::from_value(json!({ "name": "w", "steps": steps, "result": "fine" })).unwrap()
}

#[tokio::test]
async fn a_node_that_acts_on_runs_loads_and_fails_only_when_reached() {
    let told = json!([{ "name": "tell", "node": "run/signal@1",
        "inputs": { "key": "a", "name": "go" } }]);
    let now = json!([{ "name": "now", "node": "time/now@1", "inputs": {} }]);
    let (engine, _) = EngineBuilder::new()
        .workflow("workflows/tell@1", workflow(&told))
        .workflow("workflows/other@1", workflow(&now))
        .build()
        .unwrap();
    let other = engine.call("workflows/other@1", json!({})).await;
    assert_eq!(other.unwrap(), json!("fine"));
    let refused = engine.call("workflows/tell@1", json!({})).await;
    let refused = refused.unwrap_err();
    assert_eq!(refused.code, "invalid_input");
    assert!(
        refused.message.contains("run/signal@1 acts on runs"),
        "{}",
        refused.message
    );
}
