//! CORE-29: a queue job delivered again after its replica died mid-step runs the step on the
//! run's next attempt, with the same step key. A handler that arms a payment on attempt 1 and
//! sends it only on the armed attempt must not see attempt 1 twice (the PSP charged twice).
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use blok_domain::{BlokError, JsonSchema, NodeContract};
use blok_engine::{
    Clock, DispatchItem, DispatchStatus, DispatchStore, Engine, EngineBuilder, FixedClock,
    NodeContext, NodeHandler, RUN_LEASE_MS, RunJournal,
};
use blok_store_memory::MemoryStore;
use blok_triggers::{QueueJobOutcome, QueueWorker};
use serde_json::{Value, json};

type Seen = Arc<Mutex<Vec<(u32, Option<String>)>>>;

/// Keeps the `ctx.attempt` and `ctx.stepKey` of each call; its first call never returns.
struct Pay(NodeContract, Seen);

#[async_trait]
impl NodeHandler for Pay {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, _: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let call = {
            let mut seen = self.1.lock().unwrap();
            seen.push((ctx.attempt, ctx.step_key.clone()));
            seen.len()
        };
        if call == 1 {
            std::future::pending::<()>().await;
        }
        Ok(json!({ "charged": true }))
    }
}

fn engine(store: &Arc<MemoryStore>, clock: &Arc<FixedClock>, seen: &Seen) -> Arc<Engine> {
    let open = || JsonSchema::object(BTreeMap::new(), vec![]);
    let mut contract = NodeContract::new("psp/charge@1", open(), open());
    contract.effects = vec!["psp".to_owned()];
    let workflow = serde_json::from_value(json!({
        "name": "charge",
        "steps": [{ "name": "charge", "node": "psp/charge@1" }]
    }))
    .unwrap();
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(Pay(contract, Arc::clone(seen))))
        .workflow("workflows/charge@1", workflow)
        .clock(Arc::clone(clock) as Arc<dyn Clock>)
        .journal(Arc::clone(store) as Arc<dyn RunJournal>)
        .build()
        .unwrap();
    Arc::new(engine)
}

fn worker(store: &Arc<MemoryStore>, clock: &Arc<FixedClock>, seen: &Seen, id: &str) -> QueueWorker {
    let dispatch = Arc::clone(store) as Arc<dyn DispatchStore>;
    let clock_dyn = Arc::clone(clock) as Arc<dyn Clock>;
    QueueWorker::new(
        engine(store, clock, seen),
        dispatch,
        clock_dyn,
        "q",
        "workflows/charge@1",
        id,
    )
    .with_lease_ms(RUN_LEASE_MS)
    .with_max_attempts(3)
}

#[tokio::test]
async fn a_job_delivered_again_after_a_crash_runs_its_next_attempt() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FixedClock::new(1_000));
    let seen: Seen = Arc::default();
    let job = DispatchItem {
        id: "sub_1".to_owned(),
        queue: "q".to_owned(),
        payload: json!({}),
        status: DispatchStatus::Pending,
        claimed_by: None,
        lease_until_ms: None,
        attempts: 0,
        created_at_ms: 1_000,
        ..DispatchItem::default()
    };
    store.enqueue(&job).await.unwrap();

    // Replica B takes the job and dies inside the charge, after its handler saw attempt 1.
    let b = worker(&store, &clock, &seen, "b");
    let dying = tokio::spawn(async move { b.poll_once().await });
    while seen.lock().unwrap().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    dying.abort();

    // Both the job's claim and its run's lease run out; replica A gets the job again.
    clock.advance_ms(RUN_LEASE_MS + 1_000);
    let a = worker(&store, &clock, &seen, "a");
    let outcome = a.poll_once().await.unwrap().unwrap();
    assert!(
        matches!(outcome, QueueJobOutcome::Completed { .. }),
        "{outcome:?}"
    );
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert_eq!(seen[0].0, 1, "{seen:?}");
    assert_eq!(seen[1].0, 2, "the delivery again is attempt 2: {seen:?}");
    assert!(seen[0].1.is_some(), "{seen:?}");
    assert_eq!(seen[0].1, seen[1].1, "the same step key: {seen:?}");
}
