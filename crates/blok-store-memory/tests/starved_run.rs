//! A process starved of the CPU, or paused, for longer than a run's lease (BLOK-765): the run goes
//! on where it was when nobody took it meanwhile, and stops when another worker did.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use blok_domain::{BlokError, JsonSchema, NodeContract, Workflow};
use blok_engine::{
    CallOptions, Clock, EngineBuilder, NodeContext, NodeHandler, RunJournal, SystemClock,
};
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};

const LEASE_MS: u64 = 600;

/// Holds the only thread of the runtime for longer than the lease, then works a little more.
struct Starving {
    contract: NodeContract,
    started: AtomicU32,
    finished: AtomicU32,
    /// Takes the run as another process would, once its lease ran out.
    other: Option<Arc<MemoryStore>>,
}

#[async_trait]
impl NodeHandler for Starving {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, _: Value, _: &NodeContext) -> Result<Value, BlokError> {
        self.started.fetch_add(1, Ordering::SeqCst);
        // The lease is watched from here on.
        tokio::time::sleep(Duration::from_millis(50)).await;
        std::thread::sleep(Duration::from_millis(LEASE_MS + 100));
        if let Some(store) = &self.other {
            // Past the wait of a run whose holder is gone, which would only make the test longer.
            let now = SystemClock.now_ms() + 60_000;
            let taken = store.claim_runs("other", now, 60_000, 10).await?;
            assert_eq!(taken.len(), 1, "its lease ran out");
        }
        tokio::time::sleep(Duration::from_millis(LEASE_MS)).await;
        self.finished.fetch_add(1, Ordering::SeqCst);
        Ok(json!({}))
    }
}

/// How the run ended, and how many times its step started and finished.
async fn starved(taken: bool) -> (Result<Value, BlokError>, u32, u32) {
    let store = Arc::new(MemoryStore::new());
    let empty = || JsonSchema::object(BTreeMap::new(), vec![]);
    let mut contract = NodeContract::new("t/starving@1", empty(), empty());
    contract.effects = vec!["http".to_owned()];
    let node = Arc::new(Starving {
        contract,
        started: AtomicU32::new(0),
        finished: AtomicU32::new(0),
        other: taken.then(|| Arc::clone(&store)),
    });
    let steps = json!([{ "name": "work", "node": "t/starving@1" }]);
    let workflow: Workflow =
        serde_json::from_value(json!({ "name": "w", "steps": steps, "result": "fine" })).unwrap();
    let (engine, _) = EngineBuilder::new()
        .node(Arc::clone(&node) as Arc<dyn NodeHandler>)
        .workflow("workflows/w@1", workflow)
        .journal(store as Arc<dyn RunJournal>)
        .run_lease_ms(LEASE_MS)
        .build()
        .unwrap();
    let options = CallOptions {
        run_id: Some("run_starved".to_owned()),
        ..CallOptions::default()
    };
    let out = engine
        .call_with_options("workflows/w@1", json!({}), options)
        .await;
    let count = |n: &AtomicU32| n.load(Ordering::SeqCst);
    (out, count(&node.started), count(&node.finished))
}

#[tokio::test]
async fn a_starved_run_that_nobody_took_goes_on() {
    let (out, started, finished) = starved(false).await;
    assert_eq!(out.unwrap(), json!("fine"));
    assert_eq!((started, finished), (1, 1));
}

#[tokio::test]
async fn a_starved_run_that_another_worker_took_stops() {
    let (out, started, finished) = starved(true).await;
    assert_eq!(out.unwrap_err().code, "run_retrying");
    assert_eq!((started, finished), (1, 0));
}
