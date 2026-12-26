//! What the Studio's live view costs a run (BLOK-436): plain runs of three steps while nobody
//! watches, while somebody watches another workflow, and while somebody watches this one.
//! `cargo test --release -p blok-store-sql --test live_cost -- --ignored --nocapture`.
#![allow(clippy::unwrap_used, clippy::print_stdout)]

use std::sync::Arc;
use std::time::Instant;

use blok_domain::Workflow;
use blok_engine::{EngineBuilder, KvStore, TraceStore, live};
use blok_store_sql::{SqlKv, SqlStore};
use serde_json::json;

const RUNS: u32 = 20_000;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement, run by hand"]
async fn cost_of_the_live_view() {
    let url = std::env::var("BLOK_TEST_POSTGRES_URL").unwrap_or("sqlite::memory:".to_owned());
    let map = |name: &str| json!({ "name": name, "node": "data/map@1", "inputs": { "o": "${request.body}" } });
    let wf: Workflow = serde_json::from_value(json!({
        "name": "cost", "steps": [map("a"), map("b"), map("c")]
    }))
    .unwrap();
    let store = Arc::new(SqlStore::connect(&url).await.unwrap());
    let builder = EngineBuilder::new()
        .workflow("workflows/cost@1", wf)
        .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>);
    let (engine, _) = builder.build().unwrap();
    let kv = Arc::new(SqlKv::new(Arc::clone(&store), None, 0));
    live().connect(kv as Arc<dyn KvStore>);
    // A watch lasts, so the one that tells comes last; the first round warms the process up.
    for topic in [
        "",
        "",
        "workflow:workflows/other@1",
        "workflow:workflows/cost@1",
    ] {
        if !topic.is_empty() {
            live().watch(topic);
        }
        let start = Instant::now();
        for _ in 0..RUNS {
            let input = json!({ "body": { "a": 1 } });
            engine.call("workflows/cost@1", input).await.unwrap();
        }
        let us = start.elapsed().as_secs_f64() * 1e6 / f64::from(RUNS);
        store.flush().await.unwrap();
        println!("watching \"{topic}\": {us:.1} us a run");
    }
}
