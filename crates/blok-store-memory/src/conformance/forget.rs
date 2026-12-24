//! BLOK-310: an ended run keeps nothing the redactor hides, in its output, steps, undos, signals
//! or children, while whoever still reads a real value gets it.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use async_trait::async_trait;
use blok_domain::{BlokError, CODE_WORKFLOW_SUSPENDED, JsonSchema, NodeContract};
use blok_engine::{
    CallOptions, Clock, EngineBuilder, FixedClock, NodeContext, NodeHandler, RunJournal, RunStatus,
    SignalTarget,
};
use serde_json::{Value, json};

use super::run_opts;

const SECRET: &str = "plain-blok-310";

/// Answers `{ token, n, seen }`: `seen` is the token it was given. Fails while `down`, with a
/// declared error that is final.
struct Issue {
    contract: NodeContract,
    calls: Arc<AtomicU32>,
    down: Arc<AtomicBool>,
}

#[async_trait]
impl NodeHandler for Issue {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let calls = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.down.load(Ordering::SeqCst) {
            return Err(ctx.fail("refused", "no"));
        }
        let real = input["token"].is_null() || input["token"] == SECRET;
        Ok(json!({ "token": SECRET, "n": calls, "real": real }))
    }
}

struct Bed<S> {
    store: Arc<S>,
    engine: blok_engine::Engine,
    calls: Arc<AtomicU32>,
    down: Arc<AtomicBool>,
}

impl<S: RunJournal + 'static> Bed<S> {
    fn new(store: S) -> Self {
        let (calls, down) = (Arc::default(), Arc::new(AtomicBool::new(false)));
        let node = |id: &str, effects: &[&str], down: &Arc<AtomicBool>| {
            let mut contract = NodeContract::new(id, JsonSchema::any(), JsonSchema::any());
            contract.errors = vec!["refused".to_owned()];
            contract.effects = effects.iter().map(|&e| e.to_owned()).collect();
            Arc::new(Issue {
                contract,
                calls: Arc::clone(&calls),
                down: Arc::clone(down),
            })
        };
        let up = Arc::default();
        let workflows = [
            (
                "workflows/issue@1",
                json!({ "name": "Issue", "result": "${use}", "steps": [
                { "name": "free", "node": "forget/free@1" },
                { "name": "make", "node": "forget/make@1",
                  "undo": [{ "name": "back", "node": "forget/make@1" }] },
                { "name": "use", "node": "forget/use@1", "inputs": { "token": "${make.token}" } }
            ] }),
            ),
            // No undo, so a failure ends it `failed`.
            (
                "workflows/may-fail@1",
                json!({ "name": "Fail", "result": "${use}", "steps": [
                { "name": "make", "node": "forget/make@1" },
                { "name": "use", "node": "forget/use@1", "inputs": { "token": "${make.token}" } }
            ] }),
            ),
            (
                "workflows/told@1",
                json!({ "name": "Told", "result": "${told.payload}", "steps": [
                { "name": "make", "node": "forget/make@1" },
                { "name": "told", "wait": { "event": "told" } }
            ] }),
            ),
            (
                "workflows/ask@1",
                json!({ "name": "Ask", "result": "${last.real}", "steps": [
                { "name": "kid", "node": "run/start@1",
                  "inputs": { "workflow": "workflows/issue@1" } },
                { "name": "last", "node": "forget/use@1",
                  "inputs": { "token": "${kid.output.token}" } }
            ] }),
            ),
        ];
        let mut builder = EngineBuilder::new()
            .node(node("forget/free@1", &[], &up))
            .node(node("forget/make@1", &["network"], &up))
            .node(node("forget/use@1", &["network"], &down))
            .clock(Arc::new(FixedClock::new(99_700)) as Arc<dyn Clock>);
        for (id, wf) in workflows {
            builder = builder.workflow(id, serde_json::from_value(wf).unwrap());
        }
        let store = Arc::new(store);
        let engine = builder
            .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
            .build()
            .unwrap()
            .0;
        Self {
            store,
            engine,
            calls,
            down,
        }
    }

    async fn call(&self, wf: &str, options: CallOptions) -> Result<Value, BlokError> {
        self.engine.call_with_options(wf, json!({}), options).await
    }

    /// Everything the run stored, as text.
    async fn stored(&self, run_id: &str) -> String {
        let run = self.store.get_run(run_id).await.unwrap().unwrap();
        let values = self.store.stored_values(run_id).await.unwrap();
        format!("{run:?} {values:?}")
    }

    async fn output(&self, run_id: &str) -> Value {
        let run = self.store.get_run(run_id).await.unwrap().unwrap();
        run.output.unwrap()
    }

    async fn drain(&self, run_id: &str) {
        for _ in 0..6 {
            self.engine.process_claimed(50).await.unwrap();
        }
        let run = self.store.get_run(run_id).await.unwrap().unwrap();
        assert_eq!(run.status, RunStatus::Completed, "{run:?}");
    }
}

pub(super) async fn assert_an_ended_run_forgets_what_it_answered<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let bed = Bed::new(open_store().await);
    let out = bed.call("workflows/issue@1", run_opts("run_f1")).await;
    let out = out.unwrap();
    assert_eq!(out, json!({ "token": SECRET, "n": 3, "real": true }));
    let stored = bed.stored("run_f1").await;
    assert!(!stored.contains(SECRET), "{stored}");
    assert_eq!(
        bed.store.get_step("run_f1", "make").await.unwrap(),
        Some(json!({ "token": "[REDACTED]", "n": 2, "real": true }))
    );
    let undos = bed.store.list_undos("run_f1").await.unwrap();
    assert_eq!(undos[0].payload["token"], "[REDACTED]");

    // The same run started again (a job delivered twice) runs nothing and ends as it did.
    let mut again = run_opts("run_f1");
    again.caller_retries = Some(3);
    let out = bed.call("workflows/issue@1", again).await.unwrap();
    assert_eq!(out, json!({ "token": "[REDACTED]", "n": 3, "real": true }));
    assert_eq!(bed.calls.load(Ordering::SeqCst), 3);
    let run = bed.store.get_run("run_f1").await.unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Completed);
}

/// The generation that ends the run never saw what the one before it stored; an open run keeps it.
pub(super) async fn assert_a_resumed_run_forgets_what_came_before<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let bed = Bed::new(open_store().await);
    let err = bed.call("workflows/told@1", run_opts("run_f2")).await;
    assert_eq!(err.unwrap_err().code, CODE_WORKFLOW_SUSPENDED);
    let real = |step: Value| step["token"] == SECRET;
    let step = bed.store.get_step("run_f2", "make").await.unwrap();
    assert!(real(step.unwrap()), "an open run keeps what it replays");
    let target = SignalTarget::Run("run_f2".to_owned());
    let payload = json!({ "password": SECRET, "ok": 1 });
    let sent = bed.store.signal(&target, "told", &payload, "d1", 99_700);
    sent.await.unwrap();
    bed.drain("run_f2").await;
    let stored = bed.stored("run_f2").await;
    assert!(!stored.contains(SECRET), "{stored}");
    let output = bed.output("run_f2").await;
    assert_eq!(output, json!({ "password": "[REDACTED]", "ok": 1 }));
}

/// A waiting parent reads its child's real output; the parent's end takes it away.
pub(super) async fn assert_a_child_keeps_its_output_for_its_parent<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let bed = Bed::new(open_store().await);
    let err = bed.call("workflows/ask@1", run_opts("run_f3")).await;
    assert_eq!(err.unwrap_err().code, CODE_WORKFLOW_SUSPENDED);
    // One round: the child ends, its parent is due only in the next.
    bed.engine.process_claimed(50).await.unwrap();
    assert_eq!(bed.output("run_f3:kid").await["token"], SECRET);
    let steps = bed.store.stored_values("run_f3:kid").await.unwrap().steps;
    assert!(!format!("{steps:?}").contains(SECRET), "{steps:?}");

    bed.drain("run_f3").await;
    assert_eq!(bed.output("run_f3").await, json!(true), "it read the token");
    for run in ["run_f3", "run_f3:kid"] {
        let stored = bed.stored(run).await;
        assert!(!stored.contains(SECRET), "{run}: {stored}");
    }
}

/// A run whose key answers again keeps its output until its caller kept the answer.
pub(super) async fn assert_a_keyed_run_keeps_its_answer<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let bed = Bed::new(open_store().await);
    let kept = Arc::new(AtomicBool::new(false));
    let keyed = || CallOptions {
        run_key: Some("key_f4".to_owned()),
        kept_secret: Some(Arc::clone(&kept)),
        ..run_opts("run_f4")
    };
    let first = bed.call("workflows/issue@1", keyed()).await.unwrap();
    assert!(kept.load(Ordering::SeqCst));
    assert_eq!(bed.output("run_f4").await, first);
    let steps = bed.store.stored_values("run_f4").await.unwrap().steps;
    assert!(!format!("{steps:?}").contains(SECRET), "{steps:?}");
    // The same call again gets the same answer, and no step runs twice.
    let again = bed.call("workflows/issue@1", keyed()).await.unwrap();
    assert_eq!(again, first);
    assert_eq!(bed.calls.load(Ordering::SeqCst), 3);

    bed.engine.forget_answer("run_f4").await;
    let stored = bed.stored("run_f4").await;
    assert!(!stored.contains(SECRET), "{stored}");
}

/// A failed run is not replayed with placeholders, except one its caller starts again (a dead
/// letter), which goes on from the real outputs and forgets them once it ends well.
pub(super) async fn assert_a_failed_run_forgets_unless_it_is_started_again<F, Fut, S>(
    open_store: &F,
) where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let bed = Bed::new(open_store().await);
    bed.down.store(true, Ordering::SeqCst);
    let job = || CallOptions {
        caller_retries: Some(1),
        ..run_opts("run_f5_job")
    };
    let failed = bed.call("workflows/may-fail@1", job()).await;
    assert_eq!(failed.unwrap_err().code, "refused");
    let failed = bed.call("workflows/may-fail@1", run_opts("run_f5")).await;
    assert_eq!(failed.unwrap_err().code, "refused");
    let stored = bed.stored("run_f5").await;
    assert!(!stored.contains(SECRET), "{stored}");

    bed.down.store(false, Ordering::SeqCst);
    let calls = bed.calls.load(Ordering::SeqCst);
    let replay = bed.engine.resume_run("run_f5").await.unwrap_err();
    assert_eq!(replay.code, "run_input_redacted", "{replay}");
    let started = bed.call("workflows/may-fail@1", run_opts("run_f5")).await;
    assert_eq!(started.unwrap_err().code, "run_input_redacted");
    assert_eq!(bed.calls.load(Ordering::SeqCst), calls, "nothing ran");

    let done = bed.call("workflows/may-fail@1", job()).await.unwrap();
    assert_eq!(done["real"], json!(true), "it read the first try's token");
    let stored = bed.stored("run_f5_job").await;
    assert!(!stored.contains(SECRET), "{stored}");
}
