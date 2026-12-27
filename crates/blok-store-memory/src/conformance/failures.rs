//! BLOK-418 (ADR 0075): a workflow with a `runs` trigger starts once for each run that failed for
//! good, and once for many alike that fail together.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use blok_domain::{BlokError, FailureKind, JsonSchema, NodeContract};
use blok_engine::{
    CallOptions, Clock, Engine, EngineBuilder, FAILURE_GAP_MS, FixedClock, NodeContext,
    NodeHandler, RunFailure, RunJournal, RunRecord, RunStatus,
};
use serde_json::{Value, json};

use super::run_opts;

/// Fails with `code` while `down`, else answers.
struct Fails {
    contract: NodeContract,
    down: Arc<AtomicBool>,
    status: u16,
}

#[async_trait]
impl NodeHandler for Fails {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, _input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        if self.down.load(Ordering::SeqCst) {
            let err = ctx.fail("refused", r#"The bank said no: {"token":"abc123"}"#);
            return Err(err.with_http_status(self.status));
        }
        Ok(json!({}))
    }
}

struct Bed<S> {
    store: Arc<S>,
    clock: Arc<FixedClock>,
    down: Arc<AtomicBool>,
}

const PAY: &str = "workflows/billing/pay@1";
const PLAIN: &str = "workflows/billing/look@1";
const NO_UNDO: &str = "workflows/billing/stuck@1";
const HEARS: &str = "workflows/alerts/failed@1";

impl<S: RunJournal + 'static> Bed<S> {
    fn new(store: S, now: u64) -> Self {
        Self {
            store: Arc::new(store),
            clock: Arc::new(FixedClock::new(now)),
            down: Arc::new(AtomicBool::new(true)),
        }
    }

    fn engine(&self) -> Engine {
        let node = |id: &str, effect: bool, status: u16| {
            let mut contract = NodeContract::new(id, JsonSchema::any(), JsonSchema::any());
            contract.effects = effect.then(|| "test".to_owned()).into_iter().collect();
            contract.errors = vec!["refused".to_owned()];
            Arc::new(Fails {
                contract,
                down: if id == "t/ok@1" {
                    Arc::default()
                } else {
                    Arc::clone(&self.down)
                },
                status,
            })
        };
        let workflow = |wf: Value| serde_json::from_value(wf).unwrap();
        let step = |name: &str, node: &str| json!({ "name": name, "node": node });
        let caught = json!({ "name": "soft", "node": "t/fails@1", "catch": { "as": "gone" } });
        let undone =
            json!({ "name": "first", "node": "t/ok@1", "undo": [step("back", "t/fails@1")] });
        EngineBuilder::new()
            .node(node("t/ok@1", true, 500))
            .node(node("t/fails@1", true, 502))
            .node(node("t/plain@1", false, 502))
            .node(node("t/missing@1", false, 404))
            .workflow(
                PAY,
                workflow(json!({ "name": "pay", "steps": [caught, step("charge", "t/fails@1")] })),
            )
            .workflow(
                PLAIN,
                workflow(json!({ "name": "look", "steps": [step("read", "t/plain@1")] })),
            )
            .workflow(
                "workflows/billing/find@1",
                workflow(json!({ "name": "find", "steps": [step("read", "t/missing@1")] })),
            )
            // Two routes that choose the status of their errors.
            .workflow(
                "workflows/billing/chosen-500@1",
                workflow(json!({ "name": "chosen-500",
                    "trigger": { "http": { "method": "GET", "path": "/a", "errors": { "refused": 500 } } },
                    "steps": [step("read", "t/missing@1")] })),
            )
            .workflow(
                "workflows/billing/chosen-404@1",
                workflow(json!({ "name": "chosen-404",
                    "trigger": { "http": { "method": "GET", "path": "/b", "errors": { "refused": 404 } } },
                    "steps": [step("read", "t/plain@1")] })),
            )
            .workflow(
                NO_UNDO,
                workflow(json!({ "name": "stuck", "steps": [undone, step("last", "t/fails@1")] })),
            )
            .workflow(
                "workflows/other/pay@1",
                workflow(json!({ "name": "other", "steps": [step("charge", "t/fails@1")] })),
            )
            // It fails too, and starts a run that fails: neither may start another alert.
            .workflow(
                HEARS,
                workflow(json!({ "name": "alerts/failed",
                    "trigger": { "runs": { "workflows": ["billing/*"] } },
                    "steps": [
                        { "name": "child", "node": "run/start@1",
                          "inputs": { "workflow": PAY, "wait": false } },
                        step("tell", "t/fails@1"),
                    ] })),
            )
            .clock(Arc::clone(&self.clock) as Arc<dyn Clock>)
            .journal(Arc::clone(&self.store) as Arc<dyn RunJournal>)
            .build()
            .unwrap()
            .0
    }

    /// The runs of the workflow that hears about `failed`.
    async fn told(&self, run_id: &str, kind: &str, at_ms: u64) -> Option<RunRecord> {
        let id = format!("told:{run_id}:{kind}:{at_ms}:{HEARS}");
        self.store.get_run(&id).await.unwrap()
    }
}

/// Every rule of telling failures, each in an hour of its own: the stores may be one database.
pub async fn assert_failed_runs_start_the_workflows_that_hear<F, Fut, S>(open_store: F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    a_failed_run_starts_it_once(&Bed::new(open_store().await, 1_000_000)).await;
    a_run_without_a_journal_is_told_too(&Bed::new(open_store().await, 2_000_000)).await;
    a_stuck_run_is_told(&Bed::new(open_store().await, 3_000_000)).await;
    many_alike_start_one_run(&Bed::new(open_store().await, 4_000_000)).await;
    a_note_waits_for_its_run_to_end(&Bed::new(open_store().await, 5_000_000)).await;
}

async fn a_failed_run_starts_it_once<S: RunJournal + 'static>(bed: &Bed<S>) {
    let engine = bed.engine();
    let now = bed.clock.now_ms();
    let call = |id: &'static str, run: &'static str| {
        engine.call_with_options(id, json!({}), run_opts(run))
    };
    call(PAY, "f_pay").await.unwrap_err();
    // Nobody hears about this one.
    call("workflows/other/pay@1", "f_other").await.unwrap_err();
    // Two workers look at once: each failure goes to one of them.
    let other = bed.engine();
    let (one, two) = tokio::join!(engine.tell_failures(10), other.tell_failures(10));
    assert_eq!(one.unwrap() + two.unwrap(), 1);
    let run = bed.told("f_pay", "failed", now).await.expect("it started");
    let body = &run.input["body"];
    assert_eq!(run.facts.started_by.as_deref(), Some("runs"));
    assert_eq!(body["runId"], "f_pay");
    assert_eq!(body["workflow"], PAY);
    assert_eq!(body["kind"], "failed");
    assert_eq!(body["step"], "charge", "not the step whose catch took it");
    assert_eq!(body["error"]["code"], "refused");
    assert_eq!(body["count"], 1);
    assert_eq!(body["at"], "1970-01-01T00:16:40.000Z");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.starts_with("The bank said no"), "{message}");
    assert!(!message.contains("abc123"), "a secret is hidden: {message}");

    // The alert fails, and so does the run it started: neither starts an alert.
    engine.process_claimed(10).await.unwrap();
    engine.process_claimed(10).await.unwrap();
    let ended = bed.told("f_pay", "failed", now).await.unwrap();
    assert_eq!(ended.status, RunStatus::Failed);
    bed.clock.advance_ms(2 * FAILURE_GAP_MS);
    assert_eq!(engine.tell_failures(10).await.unwrap(), 0);
}

async fn a_run_without_a_journal_is_told_too<S: RunJournal + 'static>(bed: &Bed<S>) {
    let engine = bed.engine();
    let now = bed.clock.now_ms();
    let waits = |run: &str| CallOptions {
        caller_waits: true,
        ..run_opts(run)
    };
    let call = |id: &'static str, opts| engine.call_with_options(id, json!({}), opts);
    // A 404 is an answer; a 502 is a failure even when the caller hears it.
    call("workflows/billing/find@1", waits("f_404"))
        .await
        .unwrap_err();
    call(PLAIN, waits("f_502")).await.unwrap_err();
    assert_eq!(engine.tell_failures(10).await.unwrap(), 1);
    let run = bed.told("f_502", "failed", now).await.unwrap();
    assert_eq!(run.input["body"]["step"], "read");

    // The status is the one the route gives the code, whatever the error's own is.
    bed.clock.advance_ms(2 * FAILURE_GAP_MS);
    let now = bed.clock.now_ms();
    for (id, run) in [("404", "f_chosen_404"), ("500", "f_chosen_500")] {
        let id = format!("workflows/billing/chosen-{id}@1");
        let ran = engine.call_with_options(&id, json!({}), waits(run)).await;
        ran.unwrap_err();
    }
    assert_eq!(engine.tell_failures(10).await.unwrap(), 1);
    assert!(bed.told("f_chosen_500", "failed", now).await.is_some());

    // With no id at all, as a cron's.
    bed.clock.advance_ms(2 * FAILURE_GAP_MS);
    call(PLAIN, CallOptions::default()).await.unwrap_err();
    assert_eq!(engine.tell_failures(10).await.unwrap(), 1);

    // A job that kills its process each time: its run is open, and only its queue gives it up.
    let now = bed.clock.now_ms();
    let err = BlokError::unexpected("It never ended.", "test");
    engine.note_stuck("job:1", PLAIN, &err, 3).await;
    assert_eq!(engine.tell_failures(10).await.unwrap(), 1);
    let run = bed.told("job:1", "stuck", now).await.unwrap();
    assert_eq!(run.input["body"]["attempt"], 3);
}

async fn a_stuck_run_is_told<S: RunJournal + 'static>(bed: &Bed<S>) {
    let engine = bed.engine();
    let now = bed.clock.now_ms();
    engine
        .call_with_options(NO_UNDO, json!({}), run_opts("f_stuck"))
        .await
        .unwrap_err();
    let run = bed.store.get_run("f_stuck").await.unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Stuck);
    assert_eq!(engine.tell_failures(10).await.unwrap(), 1);
    assert!(bed.told("f_stuck", "stuck", now).await.is_some());
}

async fn many_alike_start_one_run<S: RunJournal + 'static>(bed: &Bed<S>) {
    let engine = bed.engine();
    let fail = |run: String| {
        let engine = &engine;
        async move {
            let opts = run_opts(&run);
            let out = engine.call_with_options(PAY, json!({}), opts).await;
            out.unwrap_err();
        }
    };
    fail("m_0".to_owned()).await;
    assert_eq!(
        engine.tell_failures(10).await.unwrap(),
        1,
        "the first at once"
    );
    let since = bed.clock.now_ms();
    for n in 1..=5 {
        bed.clock.advance_ms(1_000);
        fail(format!("m_{n}")).await;
        assert_eq!(engine.tell_failures(10).await.unwrap(), 0, "it gathers");
    }
    bed.clock.advance_ms(FAILURE_GAP_MS);
    assert_eq!(engine.tell_failures(10).await.unwrap(), 1);
    let run = bed.told("m_1", "failed", since + 1_000).await.unwrap();
    assert_eq!(run.input["body"]["count"], 5);
}

/// The process may die between the note and the run's end, and the run then end well.
async fn a_note_waits_for_its_run_to_end<S: RunJournal + 'static>(bed: &Bed<S>) {
    let engine = bed.engine();
    let now = bed.clock.now_ms();
    bed.down.store(false, Ordering::SeqCst);
    engine
        .call_with_options(PAY, json!({}), run_opts("f_well"))
        .await
        .unwrap();
    let note = |run_id: &str| RunFailure {
        run_id: run_id.to_owned(),
        kind: FailureKind::Failed,
        workflow_id: PAY.to_owned(),
        step: String::new(),
        node: "t/fails@1".to_owned(),
        code: "refused".to_owned(),
        message: "no".to_owned(),
        attempt: 1,
        started_at_ms: now,
        at_ms: now,
    };
    bed.store.note_failure(&note("f_well")).await.unwrap();
    let mut open = bed.store.get_run("f_well").await.unwrap().unwrap();
    "f_open".clone_into(&mut open.run_id);
    open.status = RunStatus::Running;
    bed.store.start_run(&open).await.unwrap();
    bed.store.note_failure(&note("f_open")).await.unwrap();
    assert_eq!(engine.tell_failures(10).await.unwrap(), 0);
    bed.clock.advance_ms(2 * FAILURE_GAP_MS);
    let later = bed.clock.now_ms();
    let taken = bed.store.take_failures(later, later + 1, 10).await.unwrap();
    let left: Vec<_> = taken.iter().map(|noted| &noted.failure.run_id).collect();
    assert_eq!(left, ["f_open"], "the one that ended well is dropped");
    assert_eq!(taken[0].run_status, Some(RunStatus::Running));
}
