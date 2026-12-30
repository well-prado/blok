//! BLOK-752: a failure that led to something stands while its run is open, and no longer. The
//! crashes themselves are in `reads_before_effects.rs`; here is what a stored failure must not do:
//! outlive its run, hold back a run a person starts again, or tell what `neverStore` hides.
#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, JsonSchema, NodeContract};
use blok_engine::{
    CallOptions, Clock, Engine, EngineBuilder, FAILED_FOR_GOOD, Fence, FixedClock, NodeContext,
    NodeHandler, RunJournal, RunStatus, SqlGateway, SqlStatement,
};
use blok_store_sql::SqlStore;
use serde_json::{Value, json};

const MARK: &str = "only-for-the-caller-752";
/// Tests side by side share a Postgres, and two may read the same time.
static NEXT: AtomicU32 = AtomicU32::new(0);

#[derive(Default)]
struct World {
    /// Whether the read has what it needs by now.
    there: AtomicBool,
    reads: AtomicU32,
    told: AtomicU32,
    /// Whether the next telling meets a passing error.
    away: AtomicBool,
}

struct Part(NodeContract, Arc<World>);

#[async_trait]
impl NodeHandler for Part {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, _: Value, _: &NodeContext) -> Result<Value, BlokError> {
        if self.0.id == "f/tell@1" {
            if self.1.away.swap(false, Ordering::SeqCst) {
                let away = BlokError::new("away", "Away.", "f/tell@1", ErrorCategory::Dependency);
                return Err(away.with_retryable(true));
            }
            self.1.told.fetch_add(1, Ordering::SeqCst);
            return Ok(json!({}));
        }
        self.1.reads.fetch_add(1, Ordering::SeqCst);
        if self.1.there.load(Ordering::SeqCst) {
            return Ok(json!({}));
        }
        let text = format!("No order for {MARK}.");
        let gone = BlokError::new("gone", text, "f/read@1", ErrorCategory::NotFound);
        Err(gone
            .with_retryable(false)
            .with_details(json!({ "who": MARK })))
    }
}

struct Bench {
    store: Arc<SqlStore>,
    engine: Engine,
    world: Arc<World>,
    clock: Arc<FixedClock>,
    run: String,
}

/// A read that fails, whose `onError` tells, waits a minute and tells again, and a step after it.
async fn bench(url: &str, never: bool) -> Bench {
    let store = Arc::new(SqlStore::connect(url).await.unwrap());
    let world = Arc::new(World::default());
    let clock = Arc::new(FixedClock::new(1_000_000));
    let part = |id: &str, effect: &str| {
        let mut contract = NodeContract::new(id, JsonSchema::any(), JsonSchema::any());
        contract.effects = vec![effect.to_owned()];
        Arc::new(Part(contract, Arc::clone(&world)))
    };
    let tell = |name: &str| json!({ "name": name, "node": "f/tell@1", "inputs": { "code": "${error.code}" } });
    let mut read = json!({ "name": "read", "node": "f/read@1",
        "onError": [tell("first"), { "name": "pause", "wait": { "for": "1m" } }, tell("second")] });
    if never {
        read["neverStore"] = json!(true);
    }
    let after = json!({ "name": "after", "node": "f/tell@1" });
    let raw = json!({ "name": "stands", "steps": [read, after], "result": { "ok": true } });
    let engine = EngineBuilder::new()
        .node(part("f/read@1", "db.read"))
        .node(part("f/tell@1", "mail"))
        .workflow("workflows/stands@1", serde_json::from_value(raw).unwrap())
        .journal(Arc::<SqlStore>::clone(&store) as Arc<dyn RunJournal>)
        .clock(Arc::<FixedClock>::clone(&clock) as Arc<dyn Clock>)
        .build()
        .unwrap()
        .0;
    let nth = NEXT.fetch_add(1, Ordering::SeqCst);
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
    Bench {
        store,
        engine,
        world,
        clock,
        run: format!("stands-{never}-{now}-{nth}"),
    }
}

impl Bench {
    /// Runs it until its `onError` waits.
    async fn until_it_waits(&self) {
        let options = CallOptions {
            run_id: Some(self.run.clone()),
            ..CallOptions::default()
        };
        let ran = self
            .engine
            .call_with_options("workflows/stands@1", json!({}), options);
        let stopped = ran.await.unwrap_err();
        assert_eq!(stopped.code, "workflow_suspended", "{stopped}");
        assert_eq!(self.status().await, RunStatus::Waiting);
        // What the run did because of the failure is behind; now the read would go well.
        self.world.there.store(true, Ordering::SeqCst);
        self.clock.advance_ms(3_600_000);
    }

    async fn status(&self) -> RunStatus {
        let run = self.store.get_run(&self.run).await.unwrap();
        run.unwrap().status
    }

    /// The failures stored for the run.
    async fn failures(&self) -> Vec<(String, Value)> {
        let steps = self.store.finished_steps(&self.run, 0).await.unwrap();
        assert!(steps.iter().all(|(key, _)| key.ends_with(FAILED_FOR_GOOD)));
        steps
    }

    async fn keeps_no_mark(&self) {
        let kept = self.kept().await;
        assert!(!kept.contains(MARK), "{kept}");
    }

    /// Every text BLOK keeps of the run.
    async fn kept(&self) -> String {
        let mut kept = String::new();
        for table in [
            "blok_runs",
            "blok_run_steps",
            "blok_run_events",
            "blok_run_undos",
        ] {
            let read = SqlStatement {
                sql: format!("SELECT * FROM {table} WHERE run_id = $1"),
                params: vec![json!(self.run)],
                expect: None,
            };
            let found = self.store.read(&[read]).await.unwrap().remove(0);
            kept += &json!(found.rows).to_string();
        }
        kept
    }
}

async fn stands_only_while_the_run_is_open(url: &str) {
    let bench = bench(url, false).await;
    bench.until_it_waits().await;
    let stored = bench.failures().await;
    assert_eq!(stored.len(), 1, "with the first effect: {stored:?}");
    assert_eq!(stored[0].0, format!("read{FAILED_FOR_GOOD}"));

    // It wakes, does not read again, and ends as it would have.
    let failed = bench.engine.resume_run(&bench.run).await.unwrap_err();
    assert_eq!(
        (failed.code.as_str(), failed.node.as_str()),
        ("gone", "f/read@1")
    );
    assert!(failed.message.contains(MARK), "{failed}");
    assert_eq!(bench.status().await, RunStatus::Failed);
    let count = |of: &AtomicU32| of.load(Ordering::SeqCst);
    assert_eq!(
        (count(&bench.world.reads), count(&bench.world.told)),
        (1, 2)
    );

    // A person starts the failed run again: the read is tried again, its `onError` not told twice.
    assert_eq!(bench.failures().await, []);
    bench.engine.resume_run(&bench.run).await.unwrap();
    assert_eq!(bench.status().await, RunStatus::Completed);
    assert_eq!(
        (count(&bench.world.reads), count(&bench.world.told)),
        (2, 3)
    );
}

/// Its `onError` meets a passing error: that is tried again, and not the step that failed.
async fn only_the_on_error_is_tried_again(url: &str) {
    let bench = bench(url, false).await;
    bench.world.away.store(true, Ordering::SeqCst);
    let options = CallOptions {
        run_id: Some(bench.run.clone()),
        ..CallOptions::default()
    };
    let ran = bench
        .engine
        .call_with_options("workflows/stands@1", json!({}), options);
    assert_eq!(ran.await.unwrap_err().code, "run_retrying");
    bench.world.there.store(true, Ordering::SeqCst);
    for ends in ["workflow_suspended", "gone"] {
        bench.clock.advance_ms(3_600_000);
        let ran = bench.engine.resume_run(&bench.run).await;
        assert_eq!(ran.unwrap_err().code, ends);
    }
    assert_eq!(bench.status().await, RunStatus::Failed);
    let count = |of: &AtomicU32| of.load(Ordering::SeqCst);
    assert_eq!(
        (count(&bench.world.reads), count(&bench.world.told)),
        (1, 2)
    );
}

async fn tells_nothing_of_a_step_that_stores_nothing(url: &str) {
    let open = bench(url, false).await;
    open.until_it_waits().await;
    assert!(open.kept().await.contains(MARK), "else this proves nothing");

    let never = bench(url, true).await;
    never.until_it_waits().await;
    assert_eq!(never.failures().await.len(), 1);
    never.keeps_no_mark().await;
    let failed = never.engine.resume_run(&never.run).await.unwrap_err();
    assert_eq!((failed.code.as_str(), failed.is_private()), ("gone", true));
    assert!(!failed.to_string().contains(MARK));
    assert_eq!(never.status().await, RunStatus::Failed);
    let count = |of: &AtomicU32| of.load(Ordering::SeqCst);
    assert_eq!(
        (count(&never.world.reads), count(&never.world.told)),
        (1, 2)
    );
    never.keeps_no_mark().await;
}

/// The store's part: a failure comes whatever the limit, stays through a release, goes with an end
/// that failed, and a worker that lost the run takes none away.
async fn goes_with_a_failed_end(url: &str) {
    let bench = bench(url, false).await;
    bench.until_it_waits().await;
    let run = bench.store.get_run(&bench.run).await.unwrap().unwrap();
    let fence = |generation| Fence {
        run_id: bench.run.clone(),
        generation,
    };
    let stale = fence(run.lease.generation + 7);
    let ended = bench
        .store
        .complete_run(&stale, RunStatus::Failed, None, Some("no"), 5);
    ended.await.unwrap_err();
    assert_eq!(
        bench.failures().await.len(),
        1,
        "a refused end takes nothing"
    );
    let last = [("last".to_owned(), json!(1))];
    let now = fence(run.lease.generation);
    let ended =
        bench
            .store
            .complete_run_with_steps(&now, &last, RunStatus::Failed, None, Some("no"), 5);
    ended.await.unwrap();
    assert_eq!(bench.failures().await, []);
    let last = bench.store.get_step(&bench.run, "last").await.unwrap();
    assert_eq!(last, Some(json!(1)));
}

fn urls() -> Vec<String> {
    let postgres = std::env::var("BLOK_TEST_POSTGRES_URL").ok();
    std::iter::once("sqlite::memory:".to_owned())
        .chain(postgres)
        .collect()
}

#[tokio::test]
async fn a_failure_stands_only_while_its_run_is_open() {
    for url in urls() {
        stands_only_while_the_run_is_open(&url).await;
    }
}

#[tokio::test]
async fn a_passing_error_in_an_on_error_does_not_try_the_step_again() {
    for url in urls() {
        only_the_on_error_is_tried_again(&url).await;
    }
}

#[tokio::test]
async fn a_failure_of_a_step_with_never_store_keeps_no_text() {
    for url in urls() {
        tells_nothing_of_a_step_that_stores_nothing(&url).await;
    }
}

#[tokio::test]
async fn a_failed_end_takes_the_failures_of_its_run() {
    for url in urls() {
        goes_with_a_failed_end(&url).await;
    }
}
