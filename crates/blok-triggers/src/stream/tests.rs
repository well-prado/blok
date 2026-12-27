use std::collections::BTreeMap;
use std::sync::Mutex;

use async_trait::async_trait;
use blok_domain::{ErrorCategory, JsonSchema, NodeContract};
use blok_engine::streams::{Append, StreamReset, append, list, reset};
use blok_engine::{EngineBuilder, FixedClock, NodeContext, NodeHandler, RunJournal};
use blok_store_sql::SqlStore;

use super::*;

/// Records every offset it runs; fails at `fail_at`, hangs once at `hang_at`.
struct Count {
    contract: NodeContract,
    seen: Mutex<Vec<u64>>,
    fail_at: Mutex<Option<u64>>,
    hang_at: Mutex<Option<u64>>,
    retryable: Mutex<bool>,
}

#[async_trait]
impl NodeHandler for Count {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, _: &NodeContext) -> Result<Value, BlokError> {
        let offset = input["offset"].as_u64().unwrap();
        self.seen.lock().unwrap().push(offset);
        if *self.fail_at.lock().unwrap() == Some(offset) {
            return Err(
                BlokError::new("nope", "no", "t/count@1", ErrorCategory::Validation)
                    .with_retryable(*self.retryable.lock().unwrap()),
            );
        }
        let hang = self
            .hang_at
            .lock()
            .unwrap()
            .take_if(|at| *at == offset)
            .is_some();
        if hang {
            std::future::pending::<()>().await;
        }
        Ok(json!({ "ok": true }))
    }
}

fn open() -> JsonSchema {
    JsonSchema::object(BTreeMap::new(), vec![])
}

fn count() -> Arc<Count> {
    let any = || JsonSchema::any();
    let input = JsonSchema::object(
        BTreeMap::from([("offset".to_owned(), any()), ("n".to_owned(), any())]),
        vec![],
    );
    let mut contract = NodeContract::new("t/count@1", input, open());
    contract.errors.push("nope".to_owned());
    contract.effects.push("db".to_owned());
    Arc::new(Count {
        contract,
        seen: Mutex::new(Vec::new()),
        fail_at: Mutex::new(None),
        hang_at: Mutex::new(None),
        retryable: Mutex::new(false),
    })
}

fn trigger(from: Option<StreamStart>) -> StreamTrigger {
    serde_json::from_value(json!({ "name": "orders", "group": "billing", "from": from })).unwrap()
}

struct Setup {
    store: Arc<SqlStore>,
    clock: Arc<FixedClock>,
    node: Arc<Count>,
}

impl Setup {
    async fn new() -> Self {
        Self {
            store: Arc::new(SqlStore::in_memory_sqlite().await.unwrap()),
            clock: Arc::new(FixedClock::new(1_000_000)),
            node: count(),
        }
    }

    fn worker(&self, id: &str, from: Option<StreamStart>) -> StreamWorker {
        let workflow = serde_json::from_value(json!({
            "name": "consume", "version": "1.0.0",
            "steps": [{ "name": "count", "node": "t/count@1",
                "inputs": { "offset": "${request.params.offset}", "n": "${request.body.n}" } }]
        }))
        .unwrap();
        let hears = serde_json::from_value(json!({
            "name": "alerts", "trigger": { "runs": {} }, "result": {},
            "steps": [{ "name": "tell", "node": "t/count@1", "inputs": { "offset": 99 } }]
        }))
        .unwrap();
        let (engine, _) = EngineBuilder::new()
            .workflow("workflows/alerts@1", hears)
            .node(Arc::clone(&self.node) as Arc<dyn NodeHandler>)
            .workflow("workflows/consume@1", workflow)
            .clock(Arc::clone(&self.clock) as Arc<dyn Clock>)
            .journal(Arc::clone(&self.store) as Arc<dyn RunJournal>)
            .sql(Arc::clone(&self.store) as Arc<dyn SqlGateway>)
            .build()
            .unwrap();
        StreamWorker::new(
            Arc::new(engine),
            Arc::clone(&self.store) as Arc<dyn SqlGateway>,
            Arc::clone(&self.clock) as Arc<dyn Clock>,
            trigger(from),
            "workflows/consume@1",
            id,
        )
    }

    async fn append(&self, n: u64) {
        let value = json!({ "n": n });
        let a = Append {
            stream: "orders",
            id: &format!("r{n}"),
            key: None,
            partition: None,
            value: &value,
            now_ms: self.clock.now_ms(),
        };
        append(self.store.as_ref(), &a).await.unwrap();
    }

    fn seen(&self) -> Vec<u64> {
        self.node.seen.lock().unwrap().clone()
    }

    async fn next_offset(&self) -> u64 {
        let streams = list(self.store.as_ref()).await.unwrap();
        streams[0].groups[0].next_offset
    }
}

#[tokio::test]
async fn records_run_in_order_and_the_offset_moves_after_each() {
    let s = Setup::new().await;
    let w = s.worker("w1", None);
    assert_eq!(w.start().await.unwrap(), 1);
    for n in 0..5 {
        s.append(n).await;
    }
    let poll = w.poll(0).await.unwrap();
    assert!(
        matches!(poll, PartitionPoll::CaughtUp { delivered: 5 }),
        "{poll:?}"
    );
    assert_eq!(s.seen(), vec![0, 1, 2, 3, 4]);
    assert_eq!(s.next_offset().await, 5);
    let again = w.poll(0).await.unwrap();
    assert!(
        matches!(again, PartitionPoll::CaughtUp { delivered: 0 }),
        "{again:?}"
    );
}

#[tokio::test]
async fn a_failing_record_holds_the_partition_until_it_succeeds() {
    let s = Setup::new().await;
    let w = s.worker("w1", None);
    w.start().await.unwrap();
    for n in 0..4 {
        s.append(n).await;
    }
    *s.node.fail_at.lock().unwrap() = Some(2);
    for attempt in 1..=2 {
        let poll = w.poll(0).await.unwrap();
        assert!(
            matches!(poll, PartitionPoll::Failed { offset: 2, attempts, .. } if attempts == attempt),
            "{poll:?}"
        );
    }
    assert_eq!(
        s.next_offset().await,
        2,
        "the offset stays at the failing record"
    );
    let state = list(s.store.as_ref()).await.unwrap();
    assert_eq!(state[0].groups[0].attempts, 2);
    assert_eq!(
        state[0].groups[0].last_error.as_ref().unwrap()["code"],
        "nope"
    );
    *s.node.fail_at.lock().unwrap() = None;
    let poll = w.poll(0).await.unwrap();
    assert!(
        matches!(poll, PartitionPoll::CaughtUp { delivered: 2 }),
        "{poll:?}"
    );
    assert_eq!(
        s.seen(),
        vec![0, 1, 2, 2, 2, 3],
        "nothing after 2 ran before it"
    );
    assert_eq!(
        list(s.store.as_ref()).await.unwrap()[0].groups[0].attempts,
        0
    );
}

/// BLOK-418: without `maxAttempts` the record is tried without end, so the workflows that hear of
/// failures are told once, at its fifth try; with it, when it goes to the dead stream.
#[tokio::test]
async fn a_record_that_holds_the_others_is_told_once() {
    for (max, told_at, kind) in [(None, 5, "stuck"), (Some(3), 3, "failed")] {
        let s = Setup::new().await;
        let mut w = s.worker("w1", None);
        w.trigger.max_attempts = max;
        w.start().await.unwrap();
        s.append(0).await;
        *s.node.fail_at.lock().unwrap() = Some(0);
        *s.node.retryable.lock().unwrap() = true;
        let mut told = Vec::new();
        for attempt in 1..=8 {
            let _ = w.poll(0).await.unwrap();
            s.clock.advance_ms(600_000);
            if w.engine.tell_failures(10).await.unwrap() > 0 {
                told.push(attempt);
            }
        }
        assert_eq!(told, [told_at], "{kind}");
        let store: &dyn RunJournal = s.store.as_ref();
        let runs = store
            .claim_runs("w", u64::MAX / 4, 1_000, 10)
            .await
            .unwrap();
        let alert = runs
            .iter()
            .find(|run| run.workflow_id == "workflows/alerts@1");
        assert_eq!(alert.unwrap().input["body"]["kind"], kind);
    }
}

/// BLOK-251: with `maxAttempts` a record that always fails does not hold the ones after it.
#[tokio::test]
async fn a_record_that_always_fails_goes_to_the_dead_stream_and_the_rest_go_on() {
    let s = Setup::new().await;
    let mut w = s.worker("w1", None);
    w.trigger.max_attempts = Some(3);
    w.start().await.unwrap();
    for n in 0..4 {
        s.append(n).await;
    }
    for (code_retries, fail_at, runs) in [(false, 1, 1), (true, 2, 3)] {
        *s.node.fail_at.lock().unwrap() = Some(fail_at);
        *s.node.retryable.lock().unwrap() = code_retries;
        for _ in 1..runs {
            let poll = w.poll(0).await.unwrap();
            assert!(matches!(poll, PartitionPoll::Failed { .. }), "{poll:?}");
            s.clock.advance_ms(1_000_000);
        }
        let poll = w.poll(0).await.unwrap();
        assert!(
            matches!(poll, PartitionPoll::DeadLettered { offset, attempts, .. }
                if (offset, attempts) == (fail_at, runs)),
            "{poll:?}"
        );
    }
    let poll = w.poll(0).await.unwrap();
    assert!(
        matches!(poll, PartitionPoll::CaughtUp { delivered: 1 }),
        "{poll:?}"
    );
    assert_eq!(s.seen(), vec![0, 1, 2, 2, 2, 3]);
    let dead = blok_engine::streams::fetch(s.store.as_ref(), ("orders.dead", 0), 0, 10)
        .await
        .unwrap();
    assert_eq!(dead.len(), 2);
    assert_eq!(dead[1].value["value"], json!({ "n": 2 }));
    assert_eq!(dead[1].value["error"]["code"], "nope");
    assert_eq!(dead[1].value["attempts"], 3);
}

#[tokio::test]
async fn one_worker_holds_a_partition_until_its_lease_runs_out() {
    let s = Setup::new().await;
    let (a, b) = (s.worker("a", None), s.worker("b", None));
    a.start().await.unwrap();
    b.start().await.unwrap();
    s.append(0).await;
    assert!(matches!(
        a.poll(0).await.unwrap(),
        PartitionPoll::CaughtUp { delivered: 1 }
    ));
    assert!(matches!(b.poll(0).await.unwrap(), PartitionPoll::NotHeld));
    s.clock.advance_ms(STREAM_LEASE_MS + 1);
    s.append(1).await;
    assert!(matches!(
        b.poll(0).await.unwrap(),
        PartitionPoll::CaughtUp { delivered: 1 }
    ));
    a.release(0).await.unwrap();
    assert!(
        matches!(a.poll(0).await.unwrap(), PartitionPoll::NotHeld),
        "b holds it now"
    );
    b.release(0).await.unwrap();
    assert!(matches!(
        a.poll(0).await.unwrap(),
        PartitionPoll::CaughtUp { delivered: 0 }
    ));
}

#[tokio::test]
async fn a_group_from_latest_skips_what_was_there() {
    let s = Setup::new().await;
    s.append(0).await;
    s.append(1).await;
    let w = s.worker("w1", Some(StreamStart::Latest));
    w.start().await.unwrap();
    s.append(2).await;
    assert!(matches!(
        w.poll(0).await.unwrap(),
        PartitionPoll::CaughtUp { delivered: 1 }
    ));
    assert_eq!(s.seen(), vec![2]);
}

/// The worker dies in the middle of record 2 (its task is dropped, as by `kill -9`): once its
/// lease runs out, another worker runs record 2 again and goes on. Nothing is lost, and only the
/// record in flight runs twice.
#[tokio::test]
async fn a_worker_that_dies_mid_record_loses_nothing_and_repeats_only_that_record() {
    let s = Setup::new().await;
    let a = Arc::new(s.worker("a", None));
    a.start().await.unwrap();
    for n in 0..5 {
        s.append(n).await;
    }
    *s.node.hang_at.lock().unwrap() = Some(2);
    let dying = {
        let a = Arc::clone(&a);
        tokio::spawn(async move { a.poll(0).await })
    };
    while !s.seen().contains(&2) {
        tokio::task::yield_now().await;
    }
    dying.abort();
    assert_eq!(s.next_offset().await, 2, "0 and 1 were committed");
    let b = s.worker("b", None);
    b.start().await.unwrap();
    assert!(matches!(b.poll(0).await.unwrap(), PartitionPoll::NotHeld));
    s.clock.advance_ms(60_000);
    let poll = b.poll(0).await.unwrap();
    assert!(
        matches!(poll, PartitionPoll::CaughtUp { delivered: 3 }),
        "{poll:?}"
    );
    assert_eq!(s.seen(), vec![0, 1, 2, 2, 3, 4]);
    assert_eq!(s.next_offset().await, 5);
}

/// BLOK-496: a group moved back does its records' work again, each time it is moved; a record tried
/// again after that is still one run, and one skipped forward and never run keeps its first.
#[tokio::test]
async fn a_group_moved_back_runs_its_records_again() {
    let s = Setup::new().await;
    let w = s.worker("w1", None);
    w.start().await.unwrap();
    for n in 0..3 {
        s.append(n).await;
    }
    w.poll(0).await.unwrap();
    let to = async |at| {
        let group = ("orders", "billing");
        reset(s.store.as_ref(), group, at, None, 1).await.unwrap();
    };
    to(StreamReset::Offset(1)).await;
    w.poll(0).await.unwrap();
    assert_eq!(s.seen(), vec![0, 1, 2, 1, 2]);
    to(StreamReset::Earliest).await;
    w.poll(0).await.unwrap();
    assert_eq!(s.seen()[5..], [0, 1, 2]);

    s.append(3).await;
    to(StreamReset::Latest).await;
    w.poll(0).await.unwrap();
    assert_eq!(s.seen().len(), 8, "3 was skipped");
    let h = Holder {
        replays: 2,
        ..w.holder(0)
    };
    let run = s.store.get_run(&run_id(&h, 2)).await.unwrap();
    assert!(run.is_some(), "the third time over is a run of its own");
}

/// BLOK-252: a record that kills its worker each time (no failure is ever recorded) still ends in
/// the dead stream, and the records after it run.
#[tokio::test]
async fn a_record_that_kills_the_worker_every_time_goes_to_the_dead_stream() {
    let s = Setup::new().await;
    for n in 0..3 {
        s.append(n).await;
    }
    let mut deaths = 0;
    let dead = loop {
        let mut w = s.worker(&format!("w{deaths}"), None);
        w.trigger.max_attempts = Some(2);
        w.start().await.unwrap();
        *s.node.hang_at.lock().unwrap() = Some(1);
        let runs = s.seen().len();
        let poll = tokio::spawn(async move { (w.poll(0).await, w) });
        while !poll.is_finished() && s.seen()[runs..].last() != Some(&1) {
            tokio::task::yield_now().await;
        }
        if poll.is_finished() {
            break poll.await.unwrap();
        }
        poll.abort();
        deaths += 1;
        assert!(deaths < 30, "record 1 runs without end");
        s.clock.advance_ms(60_000);
    };
    // Its first death was in the middle of a batch, so it is not counted: 2 allowed, 5 more for
    // attempts cut short.
    assert_eq!(deaths, 8);
    let (poll, w) = dead;
    assert!(
        matches!(&poll, Ok(PartitionPoll::DeadLettered { offset: 1, attempts: 8, error, .. })
            if error.code == "run_never_ended"),
        "{poll:?}"
    );
    *s.node.hang_at.lock().unwrap() = None;
    let poll = w.poll(0).await.unwrap();
    assert!(
        matches!(poll, PartitionPoll::CaughtUp { delivered: 1 }),
        "{poll:?}"
    );
    let dead = blok_engine::streams::fetch(s.store.as_ref(), ("orders.dead", 0), 0, 10)
        .await
        .unwrap();
    assert_eq!(dead.len(), 1);
    assert_eq!(dead[0].value["value"], json!({ "n": 1 }));
}

/// A worker that stops with nothing in flight leaves no count on the next record.
#[tokio::test]
async fn workers_that_die_idle_count_nothing() {
    let s = Setup::new().await;
    for n in 0..20 {
        let w = s.worker(&format!("w{n}"), None);
        w.start().await.unwrap();
        w.poll(0).await.unwrap();
        s.clock.advance_ms(60_000);
    }
    let groups = list(s.store.as_ref()).await.unwrap();
    assert_eq!(groups[0].groups[0].attempts, 0);
}

#[test]
fn a_retry_waits_longer_each_time_up_to_five_minutes() {
    for (attempts, base) in [
        (1, 500),
        (2, 1_000),
        (4, 4_000),
        (9, 128_000),
        (30, 300_000),
    ] {
        let ms = retry_after_ms(attempts);
        assert!((base / 2..=base).contains(&ms), "{attempts}: {ms}");
    }
}
