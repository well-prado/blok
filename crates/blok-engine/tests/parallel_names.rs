//! A name made inside a `conditions` or `transaction` entry of a `parallel` block is read after it,
//! as the checker says (BLOK-313).
#![allow(clippy::unwrap_used)]

use blok_domain::Workflow;
use blok_engine::EngineBuilder;
use serde_json::{Value, json};

#[tokio::test]
async fn a_step_every_branch_makes_inside_a_parallel_is_read_after_it() {
    let make =
        |from: &str| json!([{ "name": "made", "node": "data/map@1", "inputs": { "from": from } }]);
    let workflow: Workflow = serde_json::from_value(json!({
        "name": "w",
        "steps": [{ "parallel": [
            { "conditions": [
                { "if": "${request.body.n} > 1", "steps": make("many") },
                { "else": make("one") }
            ] },
            { "name": "side", "node": "data/map@1", "inputs": { "n": 1 } },
            { "name": "skipped", "node": "data/map@1", "if": "${request.body.n} > 9", "inputs": { "n": 1 } }
        ] }],
        "result": { "made": "${made.from}", "side": "${side.n}", "skipped": "${skipped.n}" }
    }))
    .unwrap();
    let (engine, _) = EngineBuilder::new()
        .workflow("workflows/w@1", workflow)
        .build()
        .unwrap();
    for (n, made) in [(1, "one"), (2, "many")] {
        let input = json!({ "body": { "n": n } });
        let out: Value = engine.call("workflows/w@1", input).await.unwrap();
        assert_eq!(out, json!({ "made": made, "side": 1 }), "{n}");
    }
}
