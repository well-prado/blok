//! A paused workflow with a `release` trigger (ADR 0082) does not run for the version published
//! meanwhile, and runs for it at the first start after somebody resumed it.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use blok_domain::Workflow;
use blok_engine::{Clock, Engine, EngineBuilder, FixedClock, RunJournal, StudioMetadataStore};
use blok_store_memory::MemoryStore;
use serde_json::json;

const SYNC: &str = "workflows/sync@1";

fn engine(store: &Arc<MemoryStore>) -> Engine {
    let sync: Workflow = serde_json::from_value(json!({
        "name": "sync",
        "trigger": { "release": {} },
        "steps": [{ "name": "id", "node": "id/uuid@1" }]
    }))
    .unwrap();
    let (engine, _) = EngineBuilder::new()
        .clock(Arc::new(FixedClock::new(1_000)) as Arc<dyn Clock>)
        .journal(Arc::clone(store) as Arc<dyn RunJournal>)
        .pauses(Arc::clone(store) as Arc<dyn StudioMetadataStore>)
        .workflow(SYNC, sync)
        .build()
        .unwrap();
    engine
}

#[tokio::test]
async fn a_paused_release_workflow_runs_for_the_version_once_resumed() {
    let store = Arc::new(MemoryStore::new());
    let engine = engine(&store);
    engine.pause(SYNC, None, None).await.unwrap();
    assert_eq!(engine.start_releases(&*store, "v1").await.unwrap(), 0);
    assert!(engine.resume(SYNC).await.unwrap());
    assert_eq!(engine.start_releases(&*store, "v1").await.unwrap(), 1);
    assert_eq!(engine.start_releases(&*store, "v1").await.unwrap(), 0);
}
