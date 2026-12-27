//! A cron tick due while every replica was down fires once when one comes back; a tick a
//! replica already fired never fires again; a cron seen for the first time fires nothing past;
//! a lease store that fails leaves the tick for the next try.
#![allow(clippy::unwrap_used, clippy::too_many_lines)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use blok_domain::{BlokError, JsonSchema, NodeContract, Workflow};
use blok_engine::{
    Clock, ConcurrencyLeaseStore, Engine, EngineBuilder, FixedClock, NodeContext, NodeHandler,
    StudioMetadataStore,
};
use blok_store_memory::MemoryStore;
use blok_triggers::{CronJob, CronScheduler, CronTickOutcome};
use chrono::DateTime;
use serde_json::{Value, json};

/// Records the tick (`scheduledAtMs`) of every run.
struct Settle {
    contract: NodeContract,
    ticks: Arc<Mutex<Vec<u64>>>,
}

#[async_trait]
impl NodeHandler for Settle {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        self.ticks
            .lock()
            .unwrap()
            .push(input["at"].as_u64().unwrap());
        Ok(json!({ "ok": true }))
    }
}

/// A lease store whose `acquire` fails while `down` is set (a database blip).
struct Flaky {
    inner: Arc<MemoryStore>,
    down: AtomicBool,
}

#[async_trait]
impl ConcurrencyLeaseStore for Flaky {
    async fn acquire(
        &self,
        scope: &str,
        key: &str,
        limit: u32,
        owner_id: &str,
        lease_ms: u64,
        now_ms: u64,
    ) -> Result<bool, BlokError> {
        if self.down.load(Ordering::SeqCst) {
            return Err(BlokError::unexpected("database unreachable", "test.leases"));
        }
        let inner = &self.inner;
        inner
            .acquire(scope, key, limit, owner_id, lease_ms, now_ms)
            .await
    }

    async fn release(&self, scope: &str, key: &str, owner_id: &str) -> Result<(), BlokError> {
        self.inner.release(scope, key, owner_id).await
    }

    async fn purge_expired(&self, now_ms: u64) -> Result<u64, BlokError> {
        self.inner.purge_expired(now_ms).await
    }

    async fn active_count(&self, scope: &str, key: &str, now_ms: u64) -> Result<u32, BlokError> {
        self.inner.active_count(scope, key, now_ms).await
    }
}

/// 2026-03-`day` at `hour`:00 UTC.
fn at(day: u32, hour: u32) -> u64 {
    let text = format!("2026-03-{day:02}T{hour:02}:00:00Z");
    u64::try_from(
        DateTime::parse_from_rfc3339(&text)
            .unwrap()
            .timestamp_millis(),
    )
    .unwrap()
}

fn engine(ticks: &Arc<Mutex<Vec<u64>>>) -> Arc<Engine> {
    engine_on(ticks, &Arc::new(MemoryStore::new()), 0)
}

/// An engine whose pauses are in `store`, on a clock that stands at `now`.
fn engine_on(ticks: &Arc<Mutex<Vec<u64>>>, store: &Arc<MemoryStore>, now: u64) -> Arc<Engine> {
    let inp = BTreeMap::from([("at".to_owned(), JsonSchema::kind("integer"))]);
    let out = BTreeMap::from([("ok".to_owned(), JsonSchema::kind("boolean"))]);
    let contract = NodeContract::new(
        "pay/settle@1",
        JsonSchema::object(inp, vec!["at".to_owned()]),
        JsonSchema::object(out, vec!["ok".to_owned()]).closed(),
    );
    let wf: Workflow = serde_json::from_value(json!({
        "name": "settle",
        "trigger": { "cron": { "schedule": "0 2 * * *", "timezone": "UTC" } },
        "steps": [{ "name": "run", "node": "pay/settle@1",
                    "inputs": { "at": "${request.params.scheduledAtMs}" } }]
    }))
    .unwrap();
    let (engine, _) = EngineBuilder::new()
        .clock(Arc::new(FixedClock::new(now)))
        .pauses(Arc::clone(store) as Arc<dyn StudioMetadataStore>)
        .node(Arc::new(Settle {
            contract,
            ticks: Arc::clone(ticks),
        }))
        .workflow("workflows/settle@1", wf.clone())
        .workflow("workflows/new@1", wf.clone())
        .workflow("workflows/late@1", wf)
        .build()
        .unwrap();
    Arc::new(engine)
}

#[tokio::test]
async fn a_tick_missed_while_down_fires_once_when_a_replica_comes_back() {
    let ticks = Arc::new(Mutex::new(Vec::new()));
    let engine = engine(&ticks);
    let store = Arc::new(MemoryStore::new());
    let leases = Arc::new(Flaky {
        inner: Arc::clone(&store),
        down: AtomicBool::new(false),
    });
    // A replica is a process booted at `booted`: nothing in memory, only the shared stores.
    let replica = |name: &str, workflow: &str, booted: u64| {
        let job = CronJob::parse(workflow, "0 2 * * *", Some("UTC"), None, 86_400_000).unwrap();
        CronScheduler::new(
            Arc::clone(&engine),
            Arc::clone(&leases) as Arc<dyn ConcurrencyLeaseStore>,
            Arc::new(FixedClock::new(booted)) as Arc<dyn Clock>,
            name,
            vec![job],
        )
        .with_marks(Arc::clone(&store) as Arc<dyn StudioMetadataStore>)
    };
    let settle = "workflows/settle@1";
    let fired = |out: &[CronTickOutcome]| -> Vec<u64> {
        out.iter()
            .filter_map(|o| match o {
                CronTickOutcome::Executed {
                    fire_at_ms, result, ..
                } => {
                    assert!(result.is_ok(), "{result:?}");
                    Some(*fire_at_ms)
                }
                CronTickOutcome::SkippedLeaseHeld { .. } => None,
            })
            .collect()
    };

    // Up at 01:00, then down over the 02:00 tick, back at 05:00: it fires 02:00, once.
    assert!(
        replica("a", settle, at(1, 1))
            .tick(at(1, 1))
            .await
            .unwrap()
            .is_empty()
    );
    let back = replica("b", settle, at(1, 5));
    assert_eq!(fired(&back.tick(at(1, 5)).await.unwrap()), [at(1, 2)]);
    assert!(back.tick(at(1, 6)).await.unwrap().is_empty());
    assert!(
        replica("c", settle, at(1, 7))
            .tick(at(1, 7))
            .await
            .unwrap()
            .is_empty()
    );

    // Three days down: only the latest tick fires, not one per missed day.
    assert_eq!(
        fired(&replica("d", settle, at(4, 5)).tick(at(4, 5)).await.unwrap()),
        [at(4, 2)]
    );

    // The database is unreachable at 02:00: the tick waits for the next try, it is not lost.
    let blip = replica("e", settle, at(5, 1));
    leases.down.store(true, Ordering::SeqCst);
    assert!(blip.tick(at(5, 2)).await.is_err());
    leases.down.store(false, Ordering::SeqCst);
    assert_eq!(
        fired(&blip.tick(at(5, 2) + 1_000).await.unwrap()),
        [at(5, 2)]
    );

    // Two replicas on the same tick: one runs it.
    let (f, g) = (
        replica("f", settle, at(6, 1)),
        replica("g", settle, at(6, 1)),
    );
    let both = [
        f.tick(at(6, 2)).await.unwrap(),
        g.tick(at(6, 2)).await.unwrap(),
    ];
    assert_eq!([fired(&both[0]), fired(&both[1])].concat(), [at(6, 2)]);

    // A cron deployed at 03:00 does not run the 02:00 it was never there for.
    assert!(
        replica("h", "workflows/new@1", at(6, 3))
            .tick(at(6, 3))
            .await
            .unwrap()
            .is_empty()
    );

    // A cron booted at 01:59:59.9 whose first tick comes after 02:00 still runs 02:00.
    let late = replica("i", "workflows/late@1", at(7, 2) - 100);
    assert_eq!(fired(&late.tick(at(7, 2) + 100).await.unwrap()), [at(7, 2)]);
    assert_eq!(
        *ticks.lock().unwrap(),
        [at(1, 2), at(4, 2), at(5, 2), at(6, 2), at(7, 2)]
    );
}

/// CLOUD-39: `*/15 * * * * *` fires four times a minute across two replicas sharing a store,
/// each tick once, whichever replica polls first.
#[tokio::test]
async fn a_seconds_schedule_fires_four_times_a_minute_across_two_replicas() {
    let ticks = Arc::new(Mutex::new(Vec::new()));
    let engine = engine(&ticks);
    let store = Arc::new(MemoryStore::new());
    let start = at(10, 3);
    let replica = |name: &str| {
        let job = CronJob::parse(
            "workflows/settle@1",
            "*/15 * * * * *",
            Some("UTC"),
            None,
            86_400_000,
        )
        .unwrap();
        CronScheduler::new(
            Arc::clone(&engine),
            Arc::clone(&store) as Arc<dyn ConcurrencyLeaseStore>,
            Arc::new(FixedClock::new(start)) as Arc<dyn Clock>,
            name,
            vec![job],
        )
        .with_marks(Arc::clone(&store) as Arc<dyn StudioMetadataStore>)
    };
    let (a, b) = (replica("a"), replica("b"));
    let (mut ran, mut skipped) = (Vec::new(), 0);
    // Both poll every 250 ms for a minute, `b` 100 ms behind `a`.
    for step in 1..=240_u64 {
        let now = start + step * 250;
        for (who, when) in [(&a, now), (&b, now + 100)] {
            for outcome in who.tick(when).await.unwrap() {
                match outcome {
                    CronTickOutcome::Executed {
                        fire_at_ms, result, ..
                    } => {
                        assert!(result.is_ok(), "{result:?}");
                        ran.push(fire_at_ms);
                    }
                    CronTickOutcome::SkippedLeaseHeld { .. } => skipped += 1,
                }
            }
        }
    }
    let want: Vec<u64> = (1..=4).map(|n| start + n * 15_000).collect();
    assert_eq!(ran, want);
    assert_eq!(*ticks.lock().unwrap(), want);
    assert_eq!(skipped, 4, "the other replica saw each tick and left it");

    // Down for 300 days, a replica back fires only the latest second, and quickly.
    let back = replica("c");
    let later = start + 300 * 86_400_000 + 7_000;
    let started = std::time::Instant::now();
    let out = back.tick(later).await.unwrap();
    assert!(matches!(
        out.as_slice(),
        [CronTickOutcome::Executed { fire_at_ms, .. }] if *fire_at_ms == later - 7_000
    ));
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}

/// BLOK-448: a paused cron fires on no replica, and once resumed it does not make up for the
/// ticks of meanwhile, on a replica that was up all along nor on one that starts then.
#[tokio::test]
async fn a_paused_cron_fires_nothing_and_does_not_catch_up() {
    let ticks = Arc::new(Mutex::new(Vec::new()));
    let store = Arc::new(MemoryStore::new());
    let settle = "workflows/settle@1";
    let scheduler = |engine: &Arc<Engine>, name: &str, booted: u64| {
        let job = CronJob::parse(settle, "0 2 * * *", Some("UTC"), None, 86_400_000).unwrap();
        CronScheduler::new(
            Arc::clone(engine),
            Arc::clone(&store) as Arc<dyn ConcurrencyLeaseStore>,
            Arc::new(FixedClock::new(booted)) as Arc<dyn Clock>,
            name,
            vec![job],
        )
        .with_marks(Arc::clone(&store) as Arc<dyn StudioMetadataStore>)
    };
    let engine = engine_on(&ticks, &store, at(3, 12));
    let up = scheduler(&engine, "up", at(1, 1));
    assert_eq!(up.tick(at(1, 2)).await.unwrap().len(), 1);

    let pause = engine.pause(settle, Some("ana".to_owned()), None).await;
    assert_eq!(pause.unwrap().by.as_deref(), Some("ana"));
    assert!(up.tick(at(2, 2)).await.unwrap().is_empty());
    let other = engine_on(&ticks, &store, at(2, 3));
    let other = scheduler(&other, "other", at(2, 3));
    assert!(other.tick(at(3, 2)).await.unwrap().is_empty());

    // Resumed on the 3rd at 12:00.
    assert!(engine.resume(settle).await.unwrap());
    assert!(up.tick(at(3, 13)).await.unwrap().is_empty());
    let started = scheduler(&engine, "started", at(3, 13));
    assert!(started.tick(at(3, 13)).await.unwrap().is_empty());
    assert_eq!(up.tick(at(4, 2)).await.unwrap().len(), 1);
    assert_eq!(ticks.lock().unwrap().len(), 2);
}

/// Loses its worker on its first `lost` calls, and records the attempt of each.
struct Cut {
    contract: NodeContract,
    lost: u32,
    calls: AtomicU32,
    attempts: Arc<Mutex<Vec<u32>>>,
}

#[async_trait]
impl NodeHandler for Cut {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, _input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        self.attempts.lock().unwrap().push(ctx.attempt);
        if self.calls.fetch_add(1, Ordering::SeqCst) < self.lost {
            let mut err = BlokError::unexpected("the worker was stopped", "ops/look@1");
            "worker_lost".clone_into(&mut err.code);
            err.retryable = true;
            return Err(err);
        }
        Ok(json!({}))
    }
}

/// BLOK-603: a tick that only reads and loses its worker (a platform stops every process of a
/// container at once) runs once more at once; lost twice it fails; one with an effect is a durable
/// run, which its claim retries and the tick never repeats.
#[tokio::test]
async fn a_tick_that_only_reads_runs_again_when_its_worker_is_lost() {
    let tick = async |lost: u32, effect: &str| {
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let open = || JsonSchema::object(BTreeMap::new(), vec![]);
        let mut contract = NodeContract::new("ops/look@1", open(), open());
        contract.effects.push(effect.to_owned());
        let wf: Workflow = serde_json::from_value(json!({
            "name": "look",
            "trigger": { "cron": { "schedule": "0 2 * * *" } },
            "steps": [{ "name": "look", "node": "ops/look@1", "inputs": {} }]
        }))
        .unwrap();
        let store = Arc::new(MemoryStore::new());
        let (engine, _) = EngineBuilder::new()
            .clock(Arc::new(FixedClock::new(at(1, 2))))
            .journal(Arc::clone(&store) as Arc<dyn blok_engine::RunJournal>)
            .node(Arc::new(Cut {
                contract,
                lost,
                calls: AtomicU32::new(0),
                attempts: Arc::clone(&attempts),
            }))
            .workflow("workflows/look@1", wf)
            .build()
            .unwrap();
        let job = CronJob::parse("workflows/look@1", "0 2 * * *", None, None, 60_000).unwrap();
        let cron = CronScheduler::new(
            Arc::new(engine),
            store,
            Arc::new(FixedClock::new(at(1, 1))),
            "a",
            vec![job],
        );
        let mut out = cron.tick(at(1, 2)).await.unwrap();
        let Some(CronTickOutcome::Executed { result, .. }) = out.pop() else {
            panic!("the tick did not run");
        };
        let seen = attempts.lock().unwrap().clone();
        (result.err().map(|err| err.code), seen)
    };
    assert_eq!(tick(1, "db.read").await, (None, vec![1, 2]));
    let lost = Some("worker_lost".to_owned());
    assert_eq!(tick(2, "db.read").await, (lost, vec![1, 2]));
    let retrying = Some(blok_engine::CODE_RUN_RETRYING.to_owned());
    assert_eq!(tick(1, "network").await, (retrying, vec![1]));
}
