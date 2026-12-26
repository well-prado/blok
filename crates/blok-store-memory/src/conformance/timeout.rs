//! BLOK-421: a run past its workflow's `timeout` starts no more steps, undoes the finished ones and
//! fails with `run_timeout`; a crash, a wait or a new delivery never starts the count again.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use async_trait::async_trait;
use blok_domain::{
    BlokError, CODE_WORKFLOW_SUSPENDED, ErrorCategory, JsonSchema, NodeContract, Workflow,
};
use blok_engine::{
    CallOptions, Clock, Engine, EngineBuilder, FixedClock, NodeContext, NodeHandler, RUN_LEASE_MS,
    RunJournal, RunLease, RunRecord, RunStatus, SignalTarget,
};
use serde_json::{Value, json};

use super::run_opts;

const MINUTE: u64 = 60_000;

/// Takes 6 minutes of the test's clock; `undo` takes none, `down` fails and may be tried again.
struct Takes {
    contract: NodeContract,
    clock: Arc<FixedClock>,
    calls: Arc<AtomicU32>,
}

#[async_trait]
impl NodeHandler for Takes {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, _input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match self.contract.id.as_str() {
            "time/undo@1" => {}
            "time/down@1" => {
                let down = BlokError::new("down", "No.", "time/down@1", ErrorCategory::Dependency);
                return Err(down.with_retryable(true));
            }
            _ => {
                self.clock.advance_ms(6 * MINUTE);
            }
        }
        Ok(json!({ "ok": true }))
    }
}

struct Bed<S> {
    store: Arc<S>,
    clock: Arc<FixedClock>,
    slow: Arc<AtomicU32>,
    pure: Arc<AtomicU32>,
    undo: Arc<AtomicU32>,
    down: Arc<AtomicU32>,
}

fn workflow(timeout: &Value, steps: &Value) -> Workflow {
    serde_json::from_value(json!({ "name": "Time", "timeout": timeout, "steps": steps })).unwrap()
}

impl<S: RunJournal + 'static> Bed<S> {
    fn new(store: S) -> Self {
        Self {
            store: Arc::new(store),
            clock: Arc::new(FixedClock::new(1_000_000)),
            slow: Arc::default(),
            pure: Arc::default(),
            undo: Arc::default(),
            down: Arc::default(),
        }
    }

    /// An engine on the store, as another replica or a new process has one.
    fn engine(&self) -> Engine {
        let node = |id: &str, effect: bool, calls: &Arc<AtomicU32>| {
            let mut contract = NodeContract::new(id, JsonSchema::any(), JsonSchema::any());
            contract.effects = effect.then(|| "test".to_owned()).into_iter().collect();
            Arc::new(Takes {
                contract,
                clock: Arc::clone(&self.clock),
                calls: Arc::clone(calls),
            })
        };
        let slow = |name: &str| {
            json!({ "name": name, "node": "time/slow@1",
                "onError": [{ "name": format!("{name}-told"), "node": "time/slow@1" }],
                "catch": { "as": format!("{name}-late") } })
        };
        let undone = |name: &str| {
            json!({ "name": name, "node": "time/slow@1",
                "undo": [{ "name": format!("{name}-back"), "node": "time/undo@1" }] })
        };
        let wait = json!({ "wait": { "event": "go" } });
        let ten = json!("10m");
        let child = json!({ "name": "child", "node": "run/start@1",
            "inputs": { "workflow": "workflows/open@1" } });
        let inner = json!({ "name": "inner", "node": "workflows/plain@1" });
        EngineBuilder::new()
            .node(node("time/slow@1", true, &self.slow))
            .node(node("time/pure@1", false, &self.pure))
            .node(node("time/undo@1", true, &self.undo))
            .node(node("time/down@1", true, &self.down))
            .workflow(
                "workflows/steps@1",
                workflow(&ten, &json!([undone("a"), undone("b"), slow("c")])),
            )
            .workflow(
                "workflows/total@1",
                workflow(&ten, &json!([undone("a"), wait, slow("b")])),
            )
            .workflow(
                "workflows/running@1",
                workflow(
                    &json!({ "running": "10m" }),
                    &json!([undone("a"), wait, slow("b"), slow("c")]),
                ),
            )
            .workflow("workflows/parent@1", workflow(&ten, &json!([child])))
            .workflow(
                "workflows/open@1",
                workflow(&json!("none"), &json!([undone("a"), wait])),
            )
            .workflow(
                "workflows/down@1",
                workflow(
                    &json!("3s"),
                    &json!([{ "name": "a", "node": "time/down@1" }]),
                ),
            )
            .workflow(
                "workflows/pure@1",
                workflow(
                    &ten,
                    &json!([{ "name": "a", "node": "time/pure@1", "each": "${request.body.items}" }]),
                ),
            )
            // Its own timeout is not read when it is called as a step.
            .workflow(
                "workflows/plain@1",
                workflow(
                    &json!("1ms"),
                    &json!([{ "name": "a", "node": "time/pure@1" }]),
                ),
            )
            .workflow("workflows/calls@1", workflow(&ten, &json!([inner])))
            .clock(Arc::clone(&self.clock) as Arc<dyn Clock>)
            .journal(Arc::clone(&self.store) as Arc<dyn RunJournal>)
            .build()
            .unwrap()
            .0
    }

    async fn run(&self, id: &str) -> RunRecord {
        self.store.get_run(id).await.unwrap().unwrap()
    }

    async fn call(&self, workflow: &str, id: &str) -> Result<Value, BlokError> {
        self.engine()
            .call_with_options(workflow, json!({}), run_opts(id))
            .await
    }

    async fn suspended(&self, workflow: &str, id: &str) {
        let err = self.call(workflow, id).await.unwrap_err();
        assert_eq!(err.code, CODE_WORKFLOW_SUSPENDED, "{err:?}");
    }

    async fn work(&self) {
        let engine = self.engine();
        while !engine.process_claimed(20).await.unwrap().is_empty() {
            self.clock.advance_ms(1);
        }
    }

    /// The run ended out of time, its `undone` finished steps undone.
    async fn timed_out(&self, id: &str, undone: u32) {
        let run = self.run(id).await;
        let error = run.error.unwrap_or_default();
        assert!(error.contains("[run_timeout]"), "{id}: {error}");
        let status = if undone == 0 {
            RunStatus::Failed
        } else {
            RunStatus::Compensated
        };
        assert_eq!(run.status, status, "{id}");
        assert_eq!(count(&self.undo), undone, "{id}");
    }
}

fn count(calls: &Arc<AtomicU32>) -> u32 {
    calls.load(Ordering::SeqCst)
}

/// Runs the whole suite; each `open_store` must reach the same empty store.
pub async fn assert_runs_have_a_timeout<F, Fut, S>(open_store: F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    Box::pin(assert_no_step_starts_after_it(open_store().await)).await;
    Box::pin(assert_a_total_wakes_a_waiting_run(open_store().await)).await;
    Box::pin(assert_the_time_running_leaves_the_waits_out(
        open_store().await,
    ))
    .await;
    Box::pin(assert_a_crash_or_a_delivery_starts_no_new_count(
        open_store().await,
    ))
    .await;
    Box::pin(assert_a_try_that_comes_too_late_is_not_waited_for(
        open_store().await,
    ))
    .await;
    Box::pin(assert_a_run_without_a_journal_stops_too(open_store().await)).await;
}

async fn assert_no_step_starts_after_it<S: RunJournal + 'static>(store: S) {
    let bed = Bed::new(store);
    let err = bed.call("workflows/steps@1", "steps").await.unwrap_err();
    assert!(err.times_run_out(), "{err:?}");
    // The step under way at 10 minutes ended; the third, its `onError` and its `catch` never ran.
    assert_eq!(count(&bed.slow), 2);
    bed.timed_out("steps", 2).await;
}

async fn assert_a_total_wakes_a_waiting_run<S: RunJournal + 'static>(store: S) {
    let bed = Bed::new(store);
    bed.suspended("workflows/total@1", "waits").await;
    bed.clock.advance_ms(4 * MINUTE - 1);
    bed.work().await;
    assert_eq!(bed.run("waits").await.status, RunStatus::Waiting);
    bed.clock.advance_ms(1);
    bed.work().await;
    bed.timed_out("waits", 1).await;

    // The run it started stops with it, and undoes its step too.
    bed.suspended("workflows/parent@1", "parent").await;
    bed.work().await;
    let child = bed.run("parent:child").await;
    assert_eq!(child.status, RunStatus::Waiting);
    bed.clock.advance_ms(10 * MINUTE);
    bed.work().await;
    let parent = bed.run("parent").await;
    assert_eq!(parent.status, RunStatus::Failed, "{:?}", parent.error);
    assert!(parent.error.unwrap().contains("[run_timeout]"));
    let child = bed.run("parent:child").await;
    assert_eq!(child.status, RunStatus::Cancelled);
    assert_eq!(child.cancel.unwrap().by.as_deref(), Some("parent"));
    assert_eq!(count(&bed.undo), 2);
}

async fn assert_the_time_running_leaves_the_waits_out<S: RunJournal + 'static>(store: S) {
    let bed = Bed::new(store);
    bed.suspended("workflows/running@1", "running").await;
    bed.clock.advance_ms(3 * 24 * 60 * MINUTE);
    bed.work().await;
    assert_eq!(bed.run("running").await.status, RunStatus::Waiting);
    let go = SignalTarget::Run("running".to_owned());
    bed.engine()
        .signal(&go, "go", &json!(1), None)
        .await
        .unwrap();
    bed.work().await;
    // 6 minutes before the wait and 6 after: the third step has no time left.
    assert_eq!(count(&bed.slow), 2);
    assert_eq!(bed.run("running").await.waited_ms, 3 * 24 * 60 * MINUTE);
    bed.timed_out("running", 1).await;
}

async fn assert_a_crash_or_a_delivery_starts_no_new_count<S: RunJournal + 'static>(store: S) {
    let bed = Bed::new(store);
    bed.suspended("workflows/total@1", "died").await;
    // A worker takes it and dies: the next one finds it 10 minutes after it was made.
    let now = bed.clock.now_ms();
    let held = RunRecord {
        updated_at_ms: now,
        lease: RunLease {
            owner: Some("dies".to_owned()),
            lease_until_ms: Some(now + RUN_LEASE_MS),
            next_at_ms: Some(now + 1),
            ..RunLease::default()
        },
        ..bed.run("died").await
    };
    bed.store.start_run(&held).await.unwrap();
    bed.clock.advance_ms(4 * MINUTE);
    bed.work().await;
    bed.timed_out("died", 1).await;

    // A queue job delivered again goes on with its run, and with its age.
    let deliver = || async {
        let options = CallOptions {
            caller_retries: Some(5),
            ..run_opts("delivered")
        };
        let engine = bed.engine();
        let given = json!({});
        let call = engine.call_with_options("workflows/total@1", given, options);
        call.await.unwrap_err()
    };
    let first = deliver().await;
    assert_eq!(first.code, CODE_WORKFLOW_SUSPENDED, "{first:?}");
    bed.clock.advance_ms(4 * MINUTE);
    let again = deliver().await;
    assert!(again.times_run_out() && !again.retryable, "{again:?}");
}

async fn assert_a_try_that_comes_too_late_is_not_waited_for<S: RunJournal + 'static>(store: S) {
    let bed = Bed::new(store);
    let first = bed.call("workflows/down@1", "down").await.unwrap_err();
    assert_eq!(first.code, "run_retrying", "{first:?}");
    let mut tries = 0;
    while bed.run("down").await.status.is_open() {
        bed.clock.advance_ms(100);
        bed.engine().process_claimed(20).await.unwrap();
        tries += 1;
        assert!(tries < 60, "the run never ended");
    }
    bed.timed_out("down", 0).await;
    let error = bed.run("down").await.error.unwrap();
    assert!(error.contains("\"down\": No."), "{error}");
    assert!(count(&bed.down) < 4, "{}", count(&bed.down));
}

async fn assert_a_run_without_a_journal_stops_too<S: RunJournal + 'static>(store: S) {
    let bed = Bed::new(store);
    let engine = bed.engine();
    let input = json!({ "body": { "items": [1, 2, 3, 4, 5] } });
    let err = engine
        .call_with_options("workflows/pure@1", input, run_opts("pure"))
        .await
        .unwrap_err();
    assert!(err.times_run_out(), "{err:?}");
    assert!(bed.store.get_run("pure").await.unwrap().is_none());
    // A workflow called as a step has its caller's time.
    bed.call("workflows/calls@1", "calls").await.unwrap();
}
