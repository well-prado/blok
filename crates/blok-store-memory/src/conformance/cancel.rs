//! BLOK-416: a run stops when somebody asks, whoever holds it: it starts no more steps, undoes the
//! finished ones, takes the runs it started with it, and ends in one state with who asked and why.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use blok_domain::{
    BlokError, CODE_RUN_CANCELLED, CODE_WORKFLOW_SUSPENDED, JsonSchema, NodeContract,
};
use blok_engine::{
    CallOptions, Clock, Engine, EngineBuilder, FixedClock, NodeContext, NodeHandler, RUN_LEASE_MS,
    RunJournal, RunRecord, RunStatus, SignalTarget,
};
use serde_json::{Value, json};

use super::{run_opts, wait_until};

/// Counts its calls; one with a gate waits in its first call until the gate opens.
struct Counted {
    contract: NodeContract,
    calls: Arc<AtomicU32>,
    gate: Option<Arc<AtomicBool>>,
}

#[async_trait]
impl NodeHandler for Counted {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, _input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        let first = self.calls.fetch_add(1, Ordering::SeqCst) == 0;
        if let Some(gate) = self.gate.as_ref().filter(|_| first) {
            wait_until(|| gate.load(Ordering::SeqCst)).await;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
        Ok(json!({ "ok": true }))
    }
}

/// One store, any number of engines on it: each stands for a replica.
struct Bed<S> {
    store: Arc<S>,
    clock: Arc<FixedClock>,
    first: Arc<AtomicU32>,
    second: Arc<AtomicU32>,
    undo: Arc<AtomicU32>,
    after: Arc<AtomicU32>,
    pure: Arc<AtomicU32>,
    gate: Arc<AtomicBool>,
}

impl<S: RunJournal + 'static> Bed<S> {
    fn new(store: S) -> Self {
        Self {
            store: Arc::new(store),
            clock: Arc::new(FixedClock::new(1_000_000)),
            first: Arc::default(),
            second: Arc::default(),
            undo: Arc::default(),
            after: Arc::default(),
            pure: Arc::default(),
            gate: Arc::new(AtomicBool::new(true)),
        }
    }

    fn engine(&self) -> Arc<Engine> {
        self.engine_with(RUN_LEASE_MS)
    }

    fn engine_with(&self, lease_ms: u64) -> Arc<Engine> {
        let node = |id: &str, effect: bool, calls: &Arc<AtomicU32>, gated: bool| {
            let mut contract = NodeContract::new(id, JsonSchema::any(), JsonSchema::any());
            contract.effects = effect.then(|| "test".to_owned()).into_iter().collect();
            Arc::new(Counted {
                contract,
                calls: Arc::clone(calls),
                gate: gated.then(|| Arc::clone(&self.gate)),
            })
        };
        let workflow = |steps: Value| {
            serde_json::from_value(json!({ "name": "Stop", "steps": steps })).unwrap()
        };
        let first = json!({ "name": "first", "node": "stop/first@1",
            "undo": [{ "name": "back", "node": "stop/undo@1" }] });
        let second = json!({ "name": "second", "node": "stop/second@1",
            "onError": [{ "name": "tell", "node": "stop/after@1" }],
            "catch": { "as": "refused" } });
        let after = json!({ "name": "after", "node": "stop/after@1" });
        let wait = json!({ "wait": { "event": "go" } });
        let start = |child: &str| json!({ "name": "child", "node": "run/start@1", "inputs": { "workflow": child } });
        EngineBuilder::new()
            .node(node("stop/first@1", true, &self.first, true))
            .node(node("stop/second@1", true, &self.second, false))
            .node(node("stop/undo@1", true, &self.undo, false))
            .node(node("stop/after@1", true, &self.after, false))
            .node(node("stop/pure@1", false, &self.pure, false))
            .workflow("workflows/steps@1", workflow(json!([first, second, after])))
            .workflow("workflows/waits@1", workflow(json!([wait, after])))
            .workflow("workflows/did@1", workflow(json!([first, wait, after])))
            .workflow(
                "workflows/pure@1",
                workflow(json!([{ "name": "p", "node": "stop/pure@1" }])),
            )
            .workflow(
                "workflows/parent@1",
                workflow(json!([start("workflows/middle@1")])),
            )
            .workflow(
                "workflows/middle@1",
                workflow(json!([start("workflows/did@1")])),
            )
            .workflow(
                "workflows/loop@1",
                workflow(json!([
                    { "name": "each", "node": "stop/pure@1", "each": "${request.body.items}" },
                    after
                ])),
            )
            .workflow(
                "workflows/stops@1",
                workflow(json!([{ "name": "stop", "node": "run/cancel@1",
                    "inputs": { "key": "${request.body.key}", "reason": "replaced" } }])),
            )
            .clock(Arc::clone(&self.clock) as Arc<dyn Clock>)
            .journal(Arc::clone(&self.store) as Arc<dyn RunJournal>)
            .run_lease_ms(lease_ms)
            .build()
            .unwrap()
            .0
            .into()
    }

    async fn run(&self, id: &str) -> RunRecord {
        self.store.get_run(id).await.unwrap().unwrap()
    }

    /// Starts `workflow`, which must stop at its wait.
    async fn suspended(&self, engine: &Engine, workflow: &str, id: &str, key: Option<&str>) {
        let options = CallOptions {
            run_key: key.map(ToOwned::to_owned),
            ..run_opts(id)
        };
        let err = engine
            .call_with_options(workflow, json!({}), options)
            .await
            .unwrap_err();
        assert_eq!(err.code, CODE_WORKFLOW_SUSPENDED, "{err:?}");
    }

    /// Lets the workers take what is due until nothing is.
    async fn work(&self, engine: &Engine) {
        while !engine.process_claimed(20).await.unwrap().is_empty() {
            self.clock.advance_ms(1);
        }
    }
}

fn run(id: &str) -> SignalTarget {
    SignalTarget::Run(id.to_owned())
}

fn count(calls: &Arc<AtomicU32>) -> u32 {
    calls.load(Ordering::SeqCst)
}

async fn stop(engine: &Engine, id: &str) -> Result<RunStatus, BlokError> {
    let by = Some("ops@acme".to_owned());
    let (_, status) = engine.cancel_run(&run(id), "wrong order", by, true).await?;
    Ok(status)
}

/// Runs the whole suite; each `open_store` must reach the same empty store.
pub async fn assert_runs_can_be_cancelled<F, Fut, S>(open_store: F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    Box::pin(assert_an_idle_run_ends_at_once(open_store().await)).await;
    Box::pin(assert_a_waiting_run_undoes_its_steps(open_store().await)).await;
    Box::pin(assert_a_run_under_way_stops_at_its_next_step(
        open_store().await,
    ))
    .await;
    Box::pin(assert_a_loop_without_effects_stops(open_store().await)).await;
    Box::pin(assert_a_crash_after_the_request_still_stops_it(
        open_store().await,
    ))
    .await;
    Box::pin(assert_the_runs_it_started_stop_too(open_store().await)).await;
    Box::pin(assert_a_key_names_one_run(open_store().await)).await;
    Box::pin(assert_a_queue_job_never_starts_it_again(open_store().await)).await;
    Box::pin(assert_a_cancel_and_an_end_leave_one_state(
        open_store().await,
    ))
    .await;
}

async fn assert_an_idle_run_ends_at_once<S: RunJournal + 'static>(store: S) {
    let bed = Bed::new(store);
    let engine = bed.engine();
    bed.suspended(&engine, "workflows/waits@1", "idle", None)
        .await;
    assert_eq!(stop(&engine, "idle").await.unwrap(), RunStatus::Cancelled);
    let ended = bed.run("idle").await;
    assert_eq!(ended.status, RunStatus::Cancelled);
    assert!(ended.error.unwrap().contains(CODE_RUN_CANCELLED));
    let asked = ended.cancel.unwrap();
    assert_eq!(asked.reason, "wrong order");
    assert_eq!(asked.by.as_deref(), Some("ops@acme"));

    // Again: the same answer, and the first request stays.
    let again = engine.cancel_run(&run("idle"), "twice", None, true).await;
    assert_eq!(again.unwrap().1, RunStatus::Cancelled);
    assert_eq!(bed.run("idle").await.cancel.unwrap().reason, "wrong order");
    // A signal, a resume or a claim no longer finds it.
    let go = engine.signal(&run("idle"), "go", &json!(1), None).await;
    assert_eq!(go.unwrap_err().code, "run_not_found");
    let resumed = engine.resume_run("idle").await.unwrap_err();
    assert_eq!(resumed.code, "run_already_finished");
    assert_eq!(count(&bed.after), 0);

    // One that ended by itself, and one that never was.
    let done = engine.call_with_options("workflows/steps@1", json!({}), run_opts("done"));
    done.await.unwrap();
    assert_eq!(
        stop(&engine, "done").await.unwrap_err().code,
        "run_already_finished"
    );
    assert_eq!(bed.run("done").await.status, RunStatus::Completed);
    assert_eq!(
        stop(&engine, "nobody").await.unwrap_err().code,
        "run_not_found"
    );
}

async fn assert_a_waiting_run_undoes_its_steps<S: RunJournal + 'static>(store: S) {
    let bed = Bed::new(store);
    let engine = bed.engine();
    bed.suspended(&engine, "workflows/did@1", "undone", None)
        .await;
    assert_eq!(stop(&engine, "undone").await.unwrap(), RunStatus::Unwinding);
    // The worker of another replica undoes it.
    bed.work(&bed.engine()).await;
    assert_eq!(bed.run("undone").await.status, RunStatus::Cancelled);
    assert_eq!((count(&bed.undo), count(&bed.after)), (1, 0));

    bed.suspended(&engine, "workflows/did@1", "kept", None)
        .await;
    engine
        .cancel_run(&run("kept"), "keep it", None, false)
        .await
        .unwrap();
    bed.work(&engine).await;
    let ended = bed.run("kept").await;
    assert_eq!(ended.status, RunStatus::Cancelled);
    assert!(!ended.cancel.unwrap().undo);
    assert_eq!(count(&bed.undo), 1, "its step was not undone");
}

async fn assert_a_run_under_way_stops_at_its_next_step<S: RunJournal + 'static>(store: S) {
    let bed = Bed::new(store);
    bed.gate.store(false, Ordering::SeqCst);
    let holder = bed.engine();
    let call = tokio::spawn(async move {
        holder
            .call_with_options("workflows/steps@1", json!({}), run_opts("live"))
            .await
    });
    wait_until(|| count(&bed.first) == 1).await;
    // Another replica takes the request.
    assert_eq!(
        stop(&bed.engine(), "live").await.unwrap(),
        RunStatus::Running
    );
    bed.gate.store(true, Ordering::SeqCst);
    let err = call.await.unwrap().unwrap_err();
    assert!(err.cancels_run(), "{err:?}");
    assert_eq!(bed.run("live").await.status, RunStatus::Cancelled);
    assert_eq!(count(&bed.second), 0, "the next step never started");
    assert_eq!(count(&bed.after), 0, "neither its onError nor its catch");
    assert_eq!(count(&bed.undo), 1);
}

async fn assert_a_loop_without_effects_stops<S: RunJournal + 'static>(store: S) {
    let bed = Bed::new(store);
    // It looks for a request each second. A lease of 300 ms ran out on a busy machine before the
    // first items, and the run ended with nobody to stop.
    let engine = bed.engine_with(3_000);
    let holder = Arc::clone(&engine);
    let items: Vec<u32> = (0..20_000).collect();
    let mut call = tokio::spawn(async move {
        let input = json!({ "body": { "items": items } });
        holder
            .call_with_options("workflows/loop@1", input, run_opts("loop"))
            .await
    });
    tokio::select! {
        () = wait_until(|| count(&bed.pure) > 3) => {}
        ended = &mut call => panic!("the loop ended before it was stopped: {ended:?}"),
    }
    stop(&engine, "loop").await.unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(20), call).await;
    let err = ended
        .expect("the loop stops at the next look")
        .unwrap()
        .unwrap_err();
    assert!(err.cancels_run(), "{err:?}");
    assert_eq!(bed.run("loop").await.status, RunStatus::Cancelled);
    assert_eq!(count(&bed.after), 0);
}

async fn assert_a_crash_after_the_request_still_stops_it<S: RunJournal + 'static>(store: S) {
    let bed = Bed::new(store);
    let holder = bed.engine();
    bed.suspended(&holder, "workflows/did@1", "crash", None)
        .await;
    // Its holder is in the middle of it when the request comes, and dies before it sees it.
    let held = RunRecord {
        updated_at_ms: bed.clock.now_ms(),
        lease: blok_engine::RunLease {
            owner: Some("dies".to_owned()),
            lease_until_ms: Some(bed.clock.now_ms() + RUN_LEASE_MS),
            next_at_ms: Some(bed.clock.now_ms() + 1),
            ..blok_engine::RunLease::default()
        },
        ..bed.run("crash").await
    };
    bed.store.start_run(&held).await.unwrap();
    let other = bed.engine();
    assert_eq!(stop(&other, "crash").await.unwrap(), RunStatus::Running);
    assert_eq!(other.claim_runs(5).await.unwrap(), vec![]);
    bed.clock.advance_ms(RUN_LEASE_MS + 1);
    bed.work(&other).await;
    assert_eq!(bed.run("crash").await.status, RunStatus::Cancelled);
    assert_eq!((count(&bed.undo), count(&bed.after)), (1, 0));
}

async fn assert_the_runs_it_started_stop_too<S: RunJournal + 'static>(store: S) {
    let bed = Bed::new(store);
    let engine = bed.engine();
    bed.suspended(&engine, "workflows/parent@1", "top", None)
        .await;
    bed.work(&engine).await;
    let (middle, leaf) = ("top:child", "top:child:child");
    assert_eq!(bed.run(leaf).await.status, RunStatus::Waiting);
    stop(&engine, "top").await.unwrap();
    bed.work(&engine).await;
    for id in ["top", middle, leaf] {
        let ended = bed.run(id).await;
        assert_eq!(ended.status, RunStatus::Cancelled, "{id}");
        assert_eq!(ended.cancel.unwrap().reason, "wrong order", "{id}");
    }
    assert_eq!(count(&bed.undo), 1, "the step the leaf had done");

    // A child stopped alone fails the step that waits for it.
    bed.suspended(&engine, "workflows/parent@1", "alone", None)
        .await;
    bed.work(&engine).await;
    stop(&engine, "alone:child").await.unwrap();
    bed.work(&engine).await;
    let parent = bed.run("alone").await;
    assert_eq!(parent.status, RunStatus::Failed);
    assert!(parent.error.unwrap().contains("child_failed"));
}

async fn assert_a_key_names_one_run<S: RunJournal + 'static>(store: S) {
    let bed = Bed::new(store);
    let engine = bed.engine();
    bed.suspended(&engine, "workflows/waits@1", "keyed-1", Some("order-1"))
        .await;
    let queued = RunRecord {
        run_id: "keyed-2".to_owned(),
        workflow_id: "workflows/pure@1".to_owned(),
        status: RunStatus::Queued,
        created_at_ms: bed.clock.now_ms(),
        plan_hash: None,
        ..bed.run("keyed-1").await
    };
    bed.store.start_child(&queued).await.unwrap();
    // One in line that never began ends without running, even when it has no effects.
    assert_eq!(
        stop(&engine, "keyed-2").await.unwrap(),
        RunStatus::Cancelled
    );
    assert_eq!(count(&bed.pure), 0);

    let input = || json!({ "body": { "key": "order-1" } });
    let stops = engine.call_with_options("workflows/stops@1", input(), run_opts("replace"));
    let out = stops.await.unwrap();
    assert_eq!(out, json!({ "run": "keyed-1", "status": "cancelling" }));
    let asked = bed.run("keyed-1").await.cancel.unwrap();
    assert_eq!(asked.by.as_deref(), Some("replace:stop"));
    bed.work(&engine).await;
    assert_eq!(bed.run("keyed-1").await.status, RunStatus::Cancelled);

    // A replay of that step, once another run holds the key, answers the run it stopped.
    bed.suspended(&engine, "workflows/waits@1", "keyed-3", Some("order-1"))
        .await;
    let target = SignalTarget::Key("order-1".to_owned());
    let reached = bed.store.cancel_run(&target, &asked, true).await.unwrap();
    assert_eq!(reached[0].run_id, "keyed-1");
    assert_eq!(bed.run("keyed-3").await.status, RunStatus::Waiting);
    let key = SignalTarget::Key("order-9".to_owned());
    let none = engine.cancel_run(&key, "nobody", None, true).await;
    assert_eq!(none.unwrap_err().code, "run_not_found");
}

/// The caller retries its run itself (a queue job, a stream record): one that was stopped is
/// refused as stopped, and one still undoing only goes on undoing.
async fn assert_a_queue_job_never_starts_it_again<S: RunJournal + 'static>(store: S) {
    let bed = Bed::new(store);
    let engine = bed.engine();
    let job = |id: &str| CallOptions {
        caller_retries: Some(3),
        ..run_opts(id)
    };
    let deliver = |id: &'static str| {
        let engine = Arc::clone(&engine);
        async move {
            let call = engine.call_with_options("workflows/did@1", json!({}), job(id));
            call.await.unwrap_err()
        }
    };
    assert_eq!(deliver("job").await.code, CODE_WORKFLOW_SUSPENDED);
    stop(&engine, "job").await.unwrap();
    // The job is delivered again before any worker undid it.
    let err = deliver("job").await;
    assert!(err.cancels_run(), "{err:?}");
    assert_eq!(bed.run("job").await.status, RunStatus::Cancelled);
    assert_eq!((count(&bed.first), count(&bed.undo)), (1, 1));
    let err = deliver("job").await;
    assert!(err.cancels_run(), "{err:?}");
    assert_eq!((count(&bed.first), count(&bed.undo)), (1, 1));
}

/// Whatever comes first, the run's end or the request, the run ends once, in that state. One asked
/// to stop while its last step works is undone too: that step may have ended early (BLOK-463).
async fn assert_a_cancel_and_an_end_leave_one_state<S: RunJournal + 'static>(store: S) {
    let bed = Bed::new(store);
    let engine = bed.engine();
    let mut completed = 0;
    // A stop reaches every run of its id in the process (`stops()`), so the suites of two stores that
    // run side by side need ids of their own here, where the moment counts.
    let suite = blok_engine::fresh_id(0);
    for n in 0..40_u32 {
        let id = format!("race-{suite}-{n}");
        let call = engine.call_with_options("workflows/steps@1", json!({}), run_opts(&id));
        let request = async {
            tokio::time::sleep(Duration::from_micros(u64::from(n) * 300)).await;
            stop(&engine, &id).await
        };
        let (ended, asked) = tokio::join!(call, request);
        let status = bed.run(&id).await.status;
        match (ended, asked) {
            (Ok(_), _) => {
                completed += 1;
                assert_eq!(status, RunStatus::Completed, "{id}");
            }
            (Err(err), Ok(_)) if err.cancels_run() => {
                assert_eq!(status, RunStatus::Cancelled, "{id}");
            }
            other => panic!("{id} ended {status:?}: {other:?}"),
        }
    }
    assert_eq!(
        count(&bed.undo),
        count(&bed.first) - completed,
        "a run that did not reach its end undid what it did"
    );
}
