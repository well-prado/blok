//! CORE-21: `serve --workers` serves every queue and the crons on their own. A job that hangs
//! holds only its own queue, and a queue runs up to its trigger's `concurrency` jobs at once.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use blok_cli::commands::dev::spawn_background_workers;
use blok_domain::{BlokError, JsonSchema, NodeContract, Workflow};
use blok_engine::{
    Clock, ConcurrencyLeaseStore, DispatchItem, DispatchStatus, DispatchStore, Engine,
    EngineBuilder, FixedClock, NodeContext, NodeHandler, RunJournal,
};
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinHandle;

const POLL_MS: u64 = 50;
const BOUND: Duration = Duration::from_secs(2);

/// A node that waits for one of its `permits` (one per call) and counts the calls it holds.
struct Gate {
    contract: NodeContract,
    permits: Semaphore,
    started: AtomicUsize,
    running: AtomicUsize,
    peak: AtomicUsize,
    done: AtomicUsize,
}

impl Gate {
    fn new(id: &str, permits: usize) -> Arc<Self> {
        let open = || JsonSchema::object(BTreeMap::new(), vec![]);
        Arc::new(Self {
            contract: NodeContract::new(id, open(), open()),
            permits: Semaphore::new(permits),
            started: AtomicUsize::new(0),
            running: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            done: AtomicUsize::new(0),
        })
    }

    fn count(n: &AtomicUsize) -> usize {
        n.load(SeqCst)
    }
}

#[async_trait]
impl NodeHandler for Gate {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, _: Value, _: &NodeContext) -> Result<Value, BlokError> {
        self.started.fetch_add(1, SeqCst);
        let now = self.running.fetch_add(1, SeqCst) + 1;
        self.peak.fetch_max(now, SeqCst);
        self.permits.acquire().await.unwrap().forget();
        self.running.fetch_sub(1, SeqCst);
        self.done.fetch_add(1, SeqCst);
        Ok(json!({}))
    }
}

fn workflow(node: &str, trigger: &Value) -> (String, Workflow) {
    let name = node.trim_start_matches("t/").trim_end_matches("@1");
    let wf =
        json!({ "name": name, "trigger": trigger, "steps": [{ "name": "run", "node": node }] });
    (
        format!("workflows/{name}@1"),
        serde_json::from_value(wf).unwrap(),
    )
}

fn engine(
    nodes: &[&Arc<Gate>],
    workflows: &[(String, Workflow)],
    store: &Arc<MemoryStore>,
    clock: &Arc<FixedClock>,
) -> Arc<Engine> {
    let mut builder = EngineBuilder::new()
        .clock(Arc::clone(clock) as Arc<dyn Clock>)
        .journal(Arc::clone(store) as Arc<dyn RunJournal>);
    for node in nodes {
        builder = builder.node(Arc::clone(node) as Arc<dyn NodeHandler>);
    }
    for (id, wf) in workflows {
        builder = builder.workflow(id, wf.clone());
    }
    Arc::new(builder.build().unwrap().0)
}

async fn enqueue(store: &MemoryStore, queue: &str, id: &str) {
    let job = DispatchItem {
        id: id.to_owned(),
        queue: queue.to_owned(),
        payload: json!({}),
        status: DispatchStatus::Pending,
        claimed_by: None,
        lease_until_ms: None,
        attempts: 0,
        created_at_ms: 0,
    };
    store.enqueue(&job).await.unwrap();
}

fn start(
    engine: Arc<Engine>,
    store: &Arc<MemoryStore>,
    workflows: &[(String, Workflow)],
) -> (watch::Sender<bool>, JoinHandle<()>) {
    let (tx, rx) = watch::channel(false);
    let dispatch = Arc::clone(store) as Arc<dyn DispatchStore>;
    let leases = Arc::clone(store) as Arc<dyn ConcurrencyLeaseStore>;
    let handle = spawn_background_workers(engine, &dispatch, &leases, workflows, (POLL_MS, 32), rx);
    (tx, handle)
}

/// Waits up to `BOUND` for `ok`.
async fn eventually(ok: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + BOUND;
    while !ok() {
        if Instant::now() > deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    true
}

/// A job in queue `a` that never ends used to stall the one worker loop: no job of queue `b` and
/// no cron ran on that replica again. On SIGTERM the job in flight finishes and nothing new is
/// claimed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_job_that_hangs_holds_neither_another_queue_nor_a_cron() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FixedClock::new(59_900)); // 100 ms before a minute starts
    let slow = Gate::new("t/slow@1", 0);
    let fast = Gate::new("t/fast@1", 1_000);
    let tick = Gate::new("t/tick@1", 1_000);
    let workflows = [
        workflow("t/slow@1", &json!({ "queue": { "name": "a" } })),
        workflow("t/fast@1", &json!({ "queue": { "name": "b" } })),
        workflow("t/tick@1", &json!({ "cron": { "schedule": "* * * * *" } })),
    ];
    let engine = engine(&[&slow, &fast, &tick], &workflows, &store, &clock);
    enqueue(&store, "a", "a1").await;
    enqueue(&store, "a", "a2").await;
    let (shutdown, handle) = start(engine, &store, &workflows);
    assert!(
        eventually(|| Gate::count(&slow.running) == 1).await,
        "queue a never started its job"
    );

    enqueue(&store, "b", "b1").await;
    clock.advance_ms(200); // the minute starts: the cron is due
    assert!(
        eventually(|| Gate::count(&fast.done) == 1).await,
        "queue b's job did not run within {BOUND:?} while queue a's job hangs"
    );
    assert!(
        eventually(|| Gate::count(&tick.done) == 1).await,
        "the cron did not fire within {BOUND:?} while queue a's job hangs"
    );
    assert_eq!(
        Gate::count(&slow.started),
        1,
        "a queue without `concurrency` runs one job at a time"
    );

    shutdown.send(true).unwrap();
    slow.permits.add_permits(2);
    tokio::time::timeout(BOUND, handle)
        .await
        .expect("the workers did not stop after the job in flight")
        .unwrap();
    assert_eq!(Gate::count(&slow.done), 1, "the job in flight finished");
    assert_eq!(
        Gate::count(&slow.started),
        1,
        "no job claimed after SIGTERM"
    );
    let left = store.claim_next("a", "probe", 1, 60_100).await.unwrap();
    assert_eq!(left.map(|j| j.id).as_deref(), Some("a2"));
}

/// A cron whose run hangs (a daily reconciliation waiting on a PSP) used to hold every other cron
/// of the replica, the minute sweeps that rescue lost work included.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cron_that_hangs_holds_no_other_cron() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FixedClock::new(59_900)); // 100 ms before a minute starts
    let slow = Gate::new("t/slow@1", 0);
    let tick = Gate::new("t/tick@1", 1_000);
    let workflows = [
        workflow("t/slow@1", &json!({ "cron": { "schedule": "* * * * *" } })),
        workflow("t/tick@1", &json!({ "cron": { "schedule": "* * * * *" } })),
    ];
    let engine = engine(&[&slow, &tick], &workflows, &store, &clock);
    let (shutdown, handle) = start(engine, &store, &workflows);
    clock.advance_ms(200); // the minute starts: both crons are due
    assert!(
        eventually(|| Gate::count(&slow.running) == 1).await,
        "the slow cron never started"
    );
    clock.advance_ms(60_000); // the next minute
    assert!(
        eventually(|| Gate::count(&tick.done) >= 2).await,
        "the other cron stopped firing while one cron hangs (fired {})",
        Gate::count(&tick.done)
    );

    shutdown.send(true).unwrap();
    slow.permits.add_permits(1);
    tokio::time::timeout(BOUND, handle)
        .await
        .expect("the workers did not stop")
        .unwrap();
}

/// `"concurrency": 2` runs two jobs of the queue at the same time, never a third, and takes the
/// next job as soon as one of them ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queue_runs_up_to_its_concurrency_at_once() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FixedClock::new(1_000));
    let slow = Gate::new("t/slow@1", 0);
    let workflows = [workflow(
        "t/slow@1",
        &json!({ "queue": { "name": "q", "concurrency": 2 } }),
    )];
    let engine = engine(&[&slow], &workflows, &store, &clock);
    for id in ["j1", "j2", "j3"] {
        enqueue(&store, "q", id).await;
    }
    let (shutdown, handle) = start(engine, &store, &workflows);
    assert!(
        eventually(|| Gate::count(&slow.running) == 2).await,
        "two jobs never ran at once (peak {})",
        Gate::count(&slow.peak)
    );
    tokio::time::sleep(Duration::from_millis(5 * POLL_MS)).await;
    assert_eq!(Gate::count(&slow.started), 2, "a third job started");

    slow.permits.add_permits(1);
    assert!(
        eventually(|| Gate::count(&slow.started) == 3).await,
        "the freed slot was not used"
    );
    assert_eq!(Gate::count(&slow.peak), 2, "more than two jobs at once");

    shutdown.send(true).unwrap();
    slow.permits.add_permits(2);
    tokio::time::timeout(BOUND, handle)
        .await
        .expect("the workers did not stop")
        .unwrap();
    assert_eq!(Gate::count(&slow.done), 3);
}
