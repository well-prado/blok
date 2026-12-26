//! What keeping the steps' values costs a run (`keepValues`, BLOK-434): plain runs of three steps
//! with a 1 KB body, one after the other, with their trace written to Postgres or SQLite.
//! `cargo test --release -p blok-store-sql --test kept_values_cost -- --ignored --nocapture`.
#![allow(clippy::unwrap_used, clippy::print_stdout)]

use std::sync::Arc;
use std::time::Instant;

use blok_domain::Workflow;
use blok_engine::{EngineBuilder, KeepValues, TraceStore};
use blok_store_sql::SqlStore;
use serde_json::json;

const RUNS: u32 = 20_000;

#[tokio::test]
#[ignore = "a measurement, run by hand"]
async fn cost_of_kept_values() {
    let url = std::env::var("BLOK_TEST_POSTGRES_URL").unwrap_or("sqlite::memory:".to_owned());
    let map = |name: &str| json!({ "name": name, "node": "data/map@1", "inputs": { "o": "${request.body}" } });
    let wf: Workflow = serde_json::from_value(json!({
        "name": "cost", "steps": [map("a"), map("b"), map("c")]
    }))
    .unwrap();
    let items: Vec<_> = (0..10)
        .map(|n| json!({ "sku": format!("sku-{n}"), "note": "x".repeat(70), "cents": n }))
        .collect();
    let request =
        json!({ "body": { "items": items }, "headers": { "authorization": "Bearer abcdefghij" } });
    for round in 0..3 {
        for keep in [KeepValues::None, KeepValues::Failures, KeepValues::All] {
            let store = Arc::new(SqlStore::connect(&url).await.unwrap());
            let builder = EngineBuilder::new()
                .workflow("workflows/cost@1", wf.clone())
                .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>)
                .keep_values(keep);
            let (engine, _) = builder.build().unwrap();
            let start = Instant::now();
            for _ in 0..RUNS {
                engine
                    .call("workflows/cost@1", request.clone())
                    .await
                    .unwrap();
            }
            let us = start.elapsed().as_secs_f64() * 1e6 / f64::from(RUNS);
            store.flush().await.unwrap();
            println!("round {round} {}: {us:.1} us a run", keep.as_str());
        }
    }
}
