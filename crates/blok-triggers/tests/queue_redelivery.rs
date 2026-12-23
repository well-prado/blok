//! CORE-29: a queue job delivered again after its replica died mid-step runs the step on the
//! run's next attempt, with the same step key. A handler that arms a payment on attempt 1 and
//! sends it only on the armed attempt must not see attempt 1 twice (the PSP charged twice).
#![allow(clippy::unwrap_used, clippy::panic)]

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

/// Kills its process at every call, as a step out of memory does: no call returns.
struct Fatal(NodeContract, Seen);

#[async_trait]
impl NodeHandler for Fatal {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, _: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let call = (ctx.attempt, ctx.step_key.clone());
        self.1.lock().unwrap().push(call);
        std::future::pending().await
    }
}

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

/// BLOK-250: a job that kills its worker at every delivery came back forever. It now ends after a
/// bounded number of deliveries, without its step being started again.
#[tokio::test]
async fn a_job_that_kills_every_worker_ends_instead_of_coming_back_forever() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FixedClock::new(1_000));
    let seen: Seen = Arc::default();
    let open = || JsonSchema::object(BTreeMap::new(), vec![]);
    let mut contract = NodeContract::new("pdf/render@1", open(), open());
    contract.effects = vec!["files".to_owned()];
    let workflow = serde_json::from_value(json!({
        "name": "render", "steps": [{ "name": "render", "node": "pdf/render@1" }]
    }))
    .unwrap();
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(Fatal(contract, Arc::clone(&seen))))
        .workflow("workflows/render@1", workflow)
        .clock(Arc::clone(&clock) as Arc<dyn Clock>)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .build()
        .unwrap();
    let engine = Arc::new(engine);
    let job = DispatchItem {
        id: "pdf_1".to_owned(),
        queue: "q".to_owned(),
        payload: json!({}),
        created_at_ms: 1_000,
        ..DispatchItem::default()
    };
    store.enqueue(&job).await.unwrap();
    let mut deaths = 0;
    let end = loop {
        let worker = QueueWorker::new(
            Arc::clone(&engine),
            Arc::clone(&store) as Arc<dyn DispatchStore>,
            Arc::clone(&clock) as Arc<dyn Clock>,
            "q",
            "workflows/render@1",
            format!("w{deaths}"),
        )
        .with_max_attempts(3);
        let before = seen.lock().unwrap().len();
        let mut poll = tokio::spawn(async move { worker.poll_once().await });
        let died = async {
            while seen.lock().unwrap().len() == before {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        };
        tokio::select! {
            end = &mut poll => break end.unwrap().unwrap().unwrap(),
            () = died => poll.abort(),
        }
        deaths += 1;
        assert!(deaths < 50, "the job still comes back");
        clock.advance_ms(RUN_LEASE_MS + 1_000);
    };
    assert_eq!(deaths, 8, "3 attempts and 5 more for the ones cut short");
    let QueueJobOutcome::FailedPermanent { error, .. } = end else {
        panic!("{end:?}");
    };
    assert_eq!(error.code, "run_never_ended");
}
