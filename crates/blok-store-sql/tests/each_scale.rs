//! BLOK-171: a durable `each` costs the same per item at 50 000 items as at 5 000.
#![allow(clippy::unwrap_used, clippy::cast_precision_loss)]

use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use blok_domain::{BlokError, NodeContract, Workflow};
use blok_engine::{CallOptions, EngineBuilder, NodeContext, NodeHandler, RunJournal, SqlGateway};
use blok_store_sql::SqlStore;
use serde_json::{Value, json};

struct Items(NodeContract);

#[async_trait]
impl NodeHandler for Items {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        let n = input["n"].as_u64().unwrap_or(0);
        Ok(json!({ "rows": (0..n).map(|i| json!({ "id": i })).collect::<Vec<_>>() }))
    }
}

fn items() -> Arc<Items> {
    Arc::new(Items(
        serde_json::from_value(json!({
            "id": "t/items@1",
            "effects": ["db"],
            "input": { "type": "object" },
            "output": { "type": "object", "additionalProperties": false, "required": ["rows"],
                "properties": { "rows": { "type": "array", "items": {
                    "type": "object", "additionalProperties": false, "required": ["id"],
                    "properties": { "id": { "type": "integer" } } } } } }
        }))
        .unwrap(),
    ))
}

fn workflow() -> Workflow {
    serde_json::from_value(json!({
        "name": "each", "version": "1.0.0",
        "steps": [
            { "name": "q", "node": "t/items@1", "inputs": { "n": "${request.body.n}" } },
            { "name": "lines", "node": "data/map@1", "each": "${q.rows}", "concurrency": 16,
              "inputs": { "ref": "${item.id}" } }
        ],
        "result": { "ok": true }
    }))
    .unwrap()
}

async fn per_item_ns(n: u64) -> f64 {
    let path = std::env::temp_dir().join(format!("blok-each-{n}-{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let store = Arc::new(
        SqlStore::connect(&format!("sqlite://{}?mode=rwc", path.display()))
            .await
            .unwrap(),
    );
    let (engine, _) = EngineBuilder::new()
        .node(items())
        .workflow("workflows/each@1", workflow())
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .sql(store as Arc<dyn SqlGateway>)
        .build()
        .unwrap();
    let started = Instant::now();
    let options = CallOptions {
        run_id: Some(format!("run-{n}")),
        ..CallOptions::default()
    };
    engine
        .call_with_options("workflows/each@1", json!({ "body": { "n": n } }), options)
        .await
        .unwrap();
    started.elapsed().as_nanos() as f64 / n as f64
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "timing: run with --ignored --nocapture"]
async fn a_durable_each_stays_linear() {
    for n in [5_000, 20_000, 50_000] {
        eprintln!("{n}: {:.0} ns/item", per_item_ns(n).await);
    }
}
