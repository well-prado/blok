//! Fault injection for durable workflows (CLOUD-37, ADR 0022): runs a workflow once cleanly, then
//! once per fault — a crash before or after each step with effects, a step delivered twice, the
//! lease lost before a step, a step failing for good, somebody stopping the run just before a
//! step, an undo delivered twice — resuming each run
//! the way a claim would, and checks that every run ends once, that no step with effects ran twice
//! and that no undo failed. The runs it starts with `run/start@1` and waits for are driven and
//! faulted with it. One it does not wait for is work of its own, with its own fault test: it only
//! runs when the run under test waits, as it may send what that waits for (BLOK-743).
//!
//! The kit's two layers go on the engine under test: [`FaultKit::outer`] with
//! [`crate::EngineBuilder::outer_layer`] (it acts around the journal) and [`FaultKit::ledger`]
//! with [`crate::EngineBuilder::layer`] (it sees only the handler calls that really happen). The
//! engine's clock must be [`FaultKit::clock`], so a crashed run's lease can be let run out.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use blok_domain::error::CODE_OUTPUT_NOT_KEPT;
use blok_domain::never_store::is_never_stored;
use blok_domain::{BlokError, CODE_WORKFLOW_SUSPENDED, DB_READ, DB_TOUCH, Principal, UnitKind};
use serde::Serialize;
use serde_json::{Value, json};

use crate::context::CallOptions;
use crate::engine::{CODE_INPUT_NOT_KEPT, Engine};
use crate::layers::{Next, StepCall, StepFailure, StepLayer, StepOutcome, runs_again};
use crate::plan::RunPlan;
use crate::ports::{
    Clock, FixedClock, RUN_LEASE_MS, RunCancel, RunEventKind, RunJournal, RunLease, RunRecord,
    RunStatus, SignalTarget,
};
use crate::tx::TxBlock;

/// One fault, at the `k`-th step with effects the run reaches (from 1), or its `k`-th undo step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "fault", content = "at", rename_all = "camelCase")]
pub enum FaultPlan {
    /// The process dies as the step is about to start.
    CrashBefore(usize),
    /// The process dies right after the step's result was journaled.
    CrashAfter(usize),
    /// The step is delivered twice (a duplicate claim or message).
    StepTwice(usize),
    /// Another worker takes the run's lease just before the step.
    LoseLease(usize),
    /// The step fails for good: the run unwinds its undos.
    Fail(usize),
    /// Somebody stops the run just before the step (BLOK-416): it never starts.
    Cancel(usize),
    /// With the last step failing for good, the `k`-th undo step is delivered twice.
    UndoTwice(usize),
}

impl FaultPlan {
    /// The fault in one word, which step it is, and whether that counts the undo steps.
    fn parts(self) -> (&'static str, usize, bool) {
        match self {
            Self::CrashBefore(k) => ("crashBefore", k, false),
            Self::CrashAfter(k) => ("crashAfter", k, false),
            Self::StepTwice(k) => ("stepTwice", k, false),
            Self::LoseLease(k) => ("loseLease", k, false),
            Self::Fail(k) => ("fail", k, false),
            Self::Cancel(k) => ("cancel", k, false),
            Self::UndoTwice(k) => ("undoTwice", k, true),
        }
    }
}

impl fmt::Display for FaultPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (name, at) = match self {
            Self::CrashBefore(k) => ("crash before step", k),
            Self::CrashAfter(k) => ("crash after step", k),
            Self::StepTwice(k) => ("step delivered twice:", k),
            Self::LoseLease(k) => ("lease lost before step", k),
            Self::Fail(k) => ("step fails for good:", k),
            Self::Cancel(k) => ("run stopped before step", k),
            Self::UndoTwice(k) => ("undo delivered twice:", k),
        };
        write!(f, "{name} #{at}")
    }
}

/// What one plan found; `problems` is empty when the run kept every promise.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FaultOutcome {
    pub plan: String,
    /// The plan's fault in one word, for a screen to say in its own: `crashBefore`.
    pub fault: String,
    /// The step the fault met, by its key in the run: `pay:charge`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    pub run_id: String,
    pub status: String,
    pub problems: Vec<String>,
}

/// Every plan's outcome, after the clean run's.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FaultReport {
    pub workflow: String,
    /// Steps with effects and undo steps the clean run reached.
    pub steps: usize,
    pub undos: usize,
    /// How the run with no fault ended, and its error when it failed.
    pub clean_status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clean_error: Option<String>,
    pub outcomes: Vec<FaultOutcome>,
    /// The workflows it started and did not wait for, which no fault met: each has its own test.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub not_followed: Vec<String>,
}

/// The node that starts a run of its own (CLOUD-33).
const START: &str = crate::nodes::start::ID;
/// How many times a run and the ones it started are resumed before the kit gives up on them.
const MAX_RESUMES: usize = 200;

/// The clean status of a run the journal does not hold: its workflow is not durable.
const NOT_JOURNALED: &str = "not started";

impl FaultReport {
    pub fn ok(&self) -> bool {
        self.clean_ok() && self.outcomes.iter().all(|o| o.problems.is_empty())
    }

    /// Whether the run with no fault ended well, or stopped at its wait for a signal. When it did
    /// not, no plan ran: a run that fails by itself says nothing about a fault.
    pub fn clean_ok(&self) -> bool {
        match self.clean_status.as_str() {
            "completed" | "waiting" => true,
            NOT_JOURNALED => self.clean_error.is_none(),
            _ => false,
        }
    }
}

#[derive(Default)]
struct KitState {
    plan: Option<FaultPlan>,
    /// The run under test, which the runs it started belong to.
    root: String,
    /// Steps with effects and undo steps of the run and of those it started, as `(run, step)` in
    /// the order they were first reached: a replay finds each in its place.
    reached: Vec<StepId>,
    undos_reached: Vec<StepId>,
    /// The runs `run/start@1` started, a run before the ones it started itself.
    children: Vec<String>,
    /// The ones of `children` nobody waits for, with their workflow.
    loose: BTreeMap<String, String>,
    /// The last step with effects of a clean run.
    last: usize,
    /// The step the plan is about, once reached.
    met: Option<String>,
    fired: bool,
    /// The journal took the request to stop the run.
    stopped: bool,
    /// Handler calls of steps with effects, each with whether what it wrote was committed when it
    /// only wrote the database: a call that was rolled back did nothing.
    ledger: Vec<(StepId, Option<Arc<AtomicBool>>)>,
}

impl KitState {
    /// Whether the run is one nobody waits for, or one that such a run started.
    fn is_loose(&self, run_id: &str) -> bool {
        self.loose.keys().any(|loose| {
            let rest = run_id.strip_prefix(loose.as_str());
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(':'))
        })
    }
}

/// A step: the run it is in, and its key there.
type StepId = (String, String);

/// The place of `step` among the ones reached, from 1. A step with no key (a run that is not
/// journaled) is never replayed: each is a new one.
fn place(reached: &mut Vec<StepId>, step: StepId) -> usize {
    let known = reached.iter().position(|seen| *seen == step);
    if let Some(at) = known.filter(|_| !step.1.is_empty()) {
        return at + 1;
    }
    reached.push(step);
    reached.len()
}

/// The kit: shared state behind both layers and the clock the engine reads.
#[derive(Clone)]
pub struct FaultKit {
    state: Arc<Mutex<KitState>>,
    clock: Arc<FixedClock>,
    journal: Arc<Mutex<Arc<dyn RunJournal>>>,
    auth: Option<Principal>,
    told: Option<Arc<Told>>,
}

/// Hears each plan's outcome as it comes, and how many plans there are.
pub type Told = dyn Fn(usize, &FaultOutcome) + Send + Sync;

impl fmt::Debug for FaultKit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FaultKit").finish_non_exhaustive()
    }
}

impl FaultKit {
    /// A kit over the journal the engine under test writes to, its clock starting at `now_ms`.
    pub fn new(journal: Arc<dyn RunJournal>, now_ms: u64) -> Self {
        Self {
            state: Arc::new(Mutex::new(KitState::default())),
            clock: Arc::new(FixedClock::new(now_ms)),
            journal: Arc::new(Mutex::new(journal)),
            auth: None,
            told: None,
        }
    }

    /// From now on the engine under test writes to `journal`: a stage that gives each run a
    /// database of its own keeps its journal there too, as `serve` does.
    pub fn use_journal(&self, journal: Arc<dyn RunJournal>) {
        *self
            .journal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = journal;
    }

    fn journal(&self) -> Arc<dyn RunJournal> {
        let held = self.journal.lock();
        Arc::clone(&held.unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    /// Tells `told` each plan's outcome as it comes, with how many plans there are.
    #[must_use]
    pub fn told_by(mut self, told: Arc<Told>) -> Self {
        self.told = Some(told);
        self
    }

    /// Runs every plan as this caller (`${auth.*}`), as an http route's signed-in user would.
    #[must_use]
    pub fn with_auth(mut self, auth: Principal) -> Self {
        self.auth = Some(auth);
        self
    }

    pub fn clock(&self) -> Arc<dyn Clock> {
        Arc::clone(&self.clock) as Arc<dyn Clock>
    }

    /// The layer that injects the faults, outside the journal.
    pub fn outer(&self) -> Arc<dyn StepLayer> {
        Arc::new(FaultLayer { kit: self.clone() })
    }

    /// The layer that records each handler call of a step with effects, inside the journal.
    pub fn ledger(&self) -> Arc<dyn StepLayer> {
        Arc::new(LedgerLayer { kit: self.clone() })
    }

    fn state(&self) -> MutexGuard<'_, KitState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn arm(&self, plan: Option<FaultPlan>) {
        *self.state() = KitState {
            plan,
            ..KitState::default()
        };
    }

    /// The run under test and the ones it started, a parent before its children.
    fn runs(&self) -> Vec<String> {
        let state = self.state();
        let mut runs = vec![state.root.clone()];
        runs.extend(state.children.iter().cloned());
        runs
    }

    /// Somebody asks to stop the run under test, and with it the ones it started. One the journal
    /// does not hold (a simple route) has nothing to stop.
    async fn stop_run(&self) {
        let cancel = RunCancel {
            reason: "the fault kit stopped it".to_owned(),
            by: Some("testkit".to_owned()),
            at_ms: self.clock.now_ms(),
            undo: true,
        };
        let target = SignalTarget::Run(self.state().root.clone());
        let asked = self.journal().cancel_run(&target, &cancel, false).await;
        self.state().stopped = asked.is_ok();
    }

    /// Another worker claims the run: its generation moves on, so the holder's writes fail.
    async fn steal_lease(&self, run_id: &str) -> Result<(), BlokError> {
        let Some(run) = self.journal().get_run(run_id).await? else {
            return Ok(());
        };
        let lease_end = run.lease.lease_until_ms.unwrap_or_default();
        let now = self.clock.now_ms().max(lease_end).saturating_add(1);
        self.clock.set_ms(now);
        let thief = RunLease {
            owner: Some("testkit-thief".to_owned()),
            lease_until_ms: Some(now.saturating_add(RUN_LEASE_MS)),
            next_at_ms: Some(now.saturating_add(RUN_LEASE_MS)),
            ..RunLease::default()
        };
        let stolen = RunRecord {
            updated_at_ms: now,
            lease: thief,
            ..run
        };
        self.journal().start_run(&stolen).await.map(|_| ())
    }
}

/// What the outer layer does with one step.
enum Act {
    Pass,
    CrashBefore,
    CrashAfter,
    Twice,
    LoseLease,
    Fail,
    Cancel,
}

struct FaultLayer {
    kit: FaultKit,
}

impl FaultLayer {
    /// Counts the step and picks what happens to it; a plan fires once per kit arming.
    fn act(&self, call: &StepCall) -> Act {
        let contract = call.handler.contract();
        if contract.kind != UnitKind::Node || !contract.changes_state() {
            return Act::Pass;
        }
        let undo = in_undo(&call.options);
        let mut state = self.kit.state();
        let step = step_id(&call.options);
        if state.is_loose(&step.0) {
            return Act::Pass;
        }
        let plan = state.plan;
        let count = if undo {
            place(&mut state.undos_reached, step)
        } else {
            place(&mut state.reached, step)
        };
        let is_it = plan
            .map(FaultPlan::parts)
            .is_some_and(|(_, k, of_undo)| k == count && of_undo == undo);
        if is_it && state.met.is_none() {
            state.met = Some(step_key(&call.options));
        }
        let act = match (plan, undo) {
            // A transaction block is one commit: nothing stops it between its steps, nor is one
            // of them delivered again without the others.
            (Some(FaultPlan::Cancel(_) | FaultPlan::StepTwice(_)), false)
                if call.options.transaction.is_some() =>
            {
                Act::Pass
            }
            (Some(FaultPlan::CrashBefore(k)), false) if k == count => Act::CrashBefore,
            (Some(FaultPlan::CrashAfter(k)), false) if k == count => Act::CrashAfter,
            (Some(FaultPlan::StepTwice(k)), false) if k == count => Act::Twice,
            (Some(FaultPlan::LoseLease(k)), false) if k == count => Act::LoseLease,
            (Some(FaultPlan::Fail(k)), false) if k == count => Act::Fail,
            (Some(FaultPlan::Cancel(k)), false) if k == count => Act::Cancel,
            (Some(FaultPlan::UndoTwice(k)), true) if k == count => Act::Twice,
            // Undos only run when the run fails: its last step does.
            (Some(FaultPlan::UndoTwice(_)), false) if count == state.last => Act::Fail,
            _ => Act::Pass,
        };
        let fails_for_good = matches!(act, Act::Fail);
        if matches!(act, Act::Pass) || (state.fired && !fails_for_good) {
            return Act::Pass;
        }
        state.fired = state.fired || undo || !matches!(plan, Some(FaultPlan::UndoTwice(_)));
        act
    }
}

#[async_trait]
impl StepLayer for FaultLayer {
    async fn call(&self, req: StepCall, next: Next<'_>) -> Result<StepOutcome, StepFailure> {
        let run_id = req.options.run_id.clone().unwrap_or_default();
        let crash = || StepFailure {
            error: BlokError::lease_lost(&run_id, "testkit"),
            attempts: 0,
        };
        match self.act(&req) {
            Act::Pass => next.run(req).await,
            Act::CrashBefore => Err(crash()),
            Act::CrashAfter => {
                next.run(req).await?;
                Err(crash())
            }
            Act::Twice => {
                let again = req.copy();
                let layers = next.layers;
                let first = Next::new(layers).run(req).await?;
                let second = Next::new(layers).run(again).await?;
                // The journal knows that a step with `neverStore` ran, not what it returned.
                let unkept = is_never_stored(&second.output);
                Ok(if unkept { first } else { second })
            }
            // The block already holds the database: its commit would be refused, so it ends as if
            // it had stopped here.
            Act::LoseLease if in_begun_block(&req.options) => {
                next.run(req).await?;
                Err(crash())
            }
            Act::LoseLease => {
                self.kit
                    .steal_lease(&run_id)
                    .await
                    .map_err(|error| StepFailure { error, attempts: 0 })?;
                next.run(req).await
            }
            Act::Cancel => {
                self.kit.stop_run().await;
                next.run(req).await
            }
            Act::Fail => Err(StepFailure {
                error: BlokError::business(
                    "testkit_failed",
                    "The fault kit failed this step.",
                    "testkit",
                )
                .with_retryable(false),
                attempts: 0,
            }),
        }
    }
}

struct LedgerLayer {
    kit: FaultKit,
}

#[async_trait]
impl StepLayer for LedgerLayer {
    async fn call(&self, req: StepCall, next: Next<'_>) -> Result<StepOutcome, StepFailure> {
        let contract = req.handler.contract();
        let step = step_id(&req.options);
        if contract.id == START {
            let child = format!("{}:{}", step.0, step.1);
            let mut state = self.kit.state();
            if !state.children.contains(&child) {
                if req.input.get("wait") == Some(&json!(false)) {
                    let workflow = req.input["workflow"].as_str().unwrap_or_default();
                    state.loose.insert(child.clone(), workflow.to_owned());
                }
                state.children.push(child);
            }
        }
        let again = req.options.never_store && runs_again(contract, &req.input);
        let counts = contract.kind == UnitKind::Node && contract.changes_state() && !again;
        // Only the database takes back what a block did.
        let only_db = contract
            .effects
            .iter()
            .all(|e| ["db", DB_READ, DB_TOUCH].contains(&e.as_str()));
        let block = req.options.transaction.as_ref().filter(|_| only_db);
        let landed = block.map(TxBlock::landed);
        let result = next.run(req).await;
        // A step that waits for the run it started is called again when that run ends.
        let waits = matches!(&result, Err(f) if f.error.code == CODE_WORKFLOW_SUSPENDED);
        if counts && !waits {
            self.kit.state().ledger.push((step, landed));
        }
        result
    }
}

/// Whether the step runs in a `transaction` block that already ran one.
fn in_begun_block(options: &CallOptions) -> bool {
    let block = options.transaction.as_ref().and_then(TxBlock::running);
    block.is_some_and(|open| !open.is_new())
}

fn step_id(options: &CallOptions) -> StepId {
    (
        options.run_id.clone().unwrap_or_default(),
        step_key(options),
    )
}

fn step_key(options: &CallOptions) -> String {
    let key = options.key.clone().unwrap_or_default();
    match &options.step_key_prefix {
        Some(prefix) => format!("{prefix}:{key}"),
        None => key,
    }
}

fn in_undo(options: &CallOptions) -> bool {
    options
        .step_key_prefix
        .as_deref()
        .is_some_and(|prefix| prefix.split(':').any(|part| part.starts_with("undo")))
}

/// Gives the engine each run of a fault test starts on. One that gives a new engine on a fresh
/// database each time keeps what a run wrote from the next one: a workflow that inserts an id of
/// its input would find it taken (BLOK-652).
#[async_trait]
pub trait FaultStage: Send + Sync {
    /// The engine for one more run, once the run before it was checked.
    async fn next(&self) -> Result<Arc<Engine>, BlokError>;
}

/// [`run_with_faults_on`] with every run on the same engine and what it writes to.
pub async fn run_with_faults(
    kit: &FaultKit,
    engine: &Arc<Engine>,
    workflow: &str,
    input: &Value,
    run_prefix: &str,
) -> Result<FaultReport, BlokError> {
    struct Same(Arc<Engine>);
    #[async_trait]
    impl FaultStage for Same {
        async fn next(&self) -> Result<Arc<Engine>, BlokError> {
            Ok(Arc::clone(&self.0))
        }
    }
    run_with_faults_on(kit, &Same(Arc::clone(engine)), workflow, input, run_prefix).await
}

/// Runs `workflow` with `input` cleanly, then under every fault plan its clean run allows, each as
/// its own run (`<prefix>-<n>`), and reports what each found. A clean run that fails ends the
/// test there ([`FaultReport::clean_ok`]).
pub async fn run_with_faults_on(
    kit: &FaultKit,
    stage: &dyn FaultStage,
    workflow: &str,
    input: &Value,
    run_prefix: &str,
) -> Result<FaultReport, BlokError> {
    kit.arm(None);
    let base_id = format!("{run_prefix}-clean");
    let refused = drive(kit, &*stage.next().await?, workflow, input, &base_id).await?;
    let base = kit.journal().get_run(&base_id).await?;
    let clean_error = match &base {
        Some(run) => run.error.clone(),
        None => refused.map(|err| format!("[{}] {}", err.code, err.message)),
    };
    let (base_status, base_output) =
        base.map_or((None, None), |run| (Some(run.status), run.output));
    let not_followed = not_followed(kit);
    let mut report = FaultReport {
        workflow: workflow.to_owned(),
        steps: kit.state().reached.len(),
        undos: 0,
        clean_status: base_status
            .map_or(NOT_JOURNALED, RunStatus::as_str)
            .to_owned(),
        clean_error,
        outcomes: Vec::new(),
        not_followed,
    };
    if !report.clean_ok() {
        return Ok(report);
    }
    // How many undo steps a failure of the last step unwinds.
    kit.arm(Some(FaultPlan::Fail(report.steps.max(1))));
    let undo_probe = format!("{run_prefix}-undos");
    drive(kit, &*stage.next().await?, workflow, input, &undo_probe).await?;
    report.undos = kit.state().undos_reached.len();
    let plans = plans(report.steps, report.undos);
    let total = plans.len();
    for (n, plan) in plans.into_iter().enumerate() {
        let run_id = format!("{run_prefix}-{n}");
        kit.arm(Some(plan));
        kit.state().last = report.steps;
        let engine = stage.next().await?;
        drive(kit, &engine, workflow, input, &run_id).await?;
        let expected = match plan {
            FaultPlan::Fail(_) | FaultPlan::UndoTwice(_) => None,
            FaultPlan::Cancel(_) if kit.state().stopped => Some((Some(RunStatus::Cancelled), None)),
            FaultPlan::CrashBefore(_) | FaultPlan::CrashAfter(_) | FaultPlan::LoseLease(_)
                if ends_unkept(kit, &engine, &run_id).await? =>
            {
                None
            }
            _ => Some((base_status, base_output.clone())),
        };
        let outcome = check(kit, &engine, plan, &run_id, expected).await?;
        if let Some(told) = &kit.told {
            told(total, &outcome);
        }
        report.outcomes.push(outcome);
    }
    Ok(report)
}

/// Whether a crash ended the run as `neverStore` says it does (ADR 0083): failed, once, for want of
/// what it did not store.
async fn ends_unkept(kit: &FaultKit, engine: &Engine, run_id: &str) -> Result<bool, BlokError> {
    let Some(run) = kit.journal().get_run(run_id).await? else {
        return Ok(false);
    };
    let holds_back = |plan: &Arc<RunPlan>| plan.holds_back();
    let error = run.error.unwrap_or_default();
    let codes = [CODE_INPUT_NOT_KEPT, CODE_OUTPUT_NOT_KEPT];
    Ok(engine.plan(&run.workflow_id).is_some_and(holds_back)
        && codes
            .iter()
            .any(|code| error.starts_with(&format!("[{code}]"))))
}

fn not_followed(kit: &FaultKit) -> Vec<String> {
    let workflows: BTreeSet<String> = kit.state().loose.values().cloned().collect();
    workflows.into_iter().collect()
}

fn plans(steps: usize, undos: usize) -> Vec<FaultPlan> {
    let mut plans = Vec::new();
    for k in 1..=steps {
        plans.extend([
            FaultPlan::CrashBefore(k),
            FaultPlan::CrashAfter(k),
            FaultPlan::StepTwice(k),
            FaultPlan::LoseLease(k),
            FaultPlan::Fail(k),
            FaultPlan::Cancel(k),
        ]);
    }
    plans.extend((1..=undos).map(FaultPlan::UndoTwice));
    plans
}

/// Starts the run, then resumes it and the runs it started as claims would until they end: past a
/// crashed holder's or a thief's lease, and past each time wait. A run waiting for a signal, or for
/// a run it started that waits for one, stops there. Returns the first call's error, the only trace
/// of a run that is not journaled.
async fn drive(
    kit: &FaultKit,
    engine: &Engine,
    workflow: &str,
    input: &Value,
    run_id: &str,
) -> Result<Option<BlokError>, BlokError> {
    run_id.clone_into(&mut kit.state().root);
    let options = CallOptions {
        run_id: Some(run_id.to_owned()),
        auth: kit.auth.clone(),
        ..CallOptions::default()
    };
    let refused = engine
        .call_with_options(workflow, input.clone(), options)
        .await
        .err();
    for _ in 0..MAX_RESUMES {
        let Some(run) = next_due(kit).await? else {
            break;
        };
        let due = run.lease.lease_until_ms.max(run.lease.next_at_ms);
        kit.clock.set_ms(
            kit.clock
                .now_ms()
                .max(due.unwrap_or_default())
                .saturating_add(1),
        );
        // How it went is in the journal, which `check` reads.
        let _ = engine.resume_run(&run.run_id).await;
    }
    Ok(refused)
}

/// The next run a claim would take, of the run under test and the ones it started: a child before
/// the parent that waits for it. One nobody waits for has its turn only while the run under test
/// waits.
async fn next_due(kit: &FaultKit) -> Result<Option<RunRecord>, BlokError> {
    // The children that have not ended, by id.
    let mut open: Vec<String> = Vec::new();
    let root = kit.state().root.clone();
    let root = kit.journal().get_run(&root).await?;
    let root_waits = root.is_some_and(|run| run.status == RunStatus::Waiting);
    for run_id in kit.runs().into_iter().rev() {
        if !root_waits && kit.state().is_loose(&run_id) {
            continue;
        }
        let Some(run) = kit.journal().get_run(&run_id).await? else {
            continue;
        };
        let waits = run.status == RunStatus::Waiting;
        let child = run.wakeup_step_key.as_deref();
        let child = child.and_then(|key| key.strip_suffix(".child"));
        let waits_for_child =
            waits && child.is_some_and(|key| open.contains(&format!("{run_id}:{key}")));
        let due = match run.status {
            RunStatus::Running | RunStatus::Unwinding => true,
            RunStatus::Waiting => run.lease.next_at_ms.is_some() && !waits_for_child,
            _ => false,
        };
        if due {
            return Ok(Some(run));
        }
        if waits || run.status == RunStatus::Queued {
            open.push(run_id);
        }
    }
    Ok(None)
}

/// The output's shape (keys and value types, not values): a fresh id or a timestamp a step
/// without effects makes differs from run to run, a missing or extra field does not.
fn shape(value: Option<&Value>) -> Value {
    match value {
        None | Some(Value::Null) => json!("null"),
        Some(Value::Bool(_)) => json!("boolean"),
        Some(Value::Number(_)) => json!("number"),
        Some(Value::String(_)) => json!("string"),
        Some(Value::Array(items)) => Value::Array(items.iter().map(|v| shape(Some(v))).collect()),
        Some(Value::Object(map)) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), shape(Some(v))))
                .collect(),
        ),
    }
}

/// The promises one run under a fault must keep.
async fn check(
    kit: &FaultKit,
    engine: &Engine,
    plan: FaultPlan,
    run_id: &str,
    expected: Option<(Option<RunStatus>, Option<Value>)>,
) -> Result<FaultOutcome, BlokError> {
    let mut problems = Vec::new();
    let run = kit.journal().get_run(run_id).await?;
    let status = run.as_ref().map(|r| r.status);
    let ended = matches!(
        status,
        Some(
            RunStatus::Completed
                | RunStatus::Failed
                | RunStatus::Compensated
                | RunStatus::Cancelled
        )
    );
    let waits = status == Some(RunStatus::Waiting);
    if !ended && !waits {
        problems.push(format!("the run did not end: {status:?}"));
    }
    if let (Some((want, output)), Some(run)) = (&expected, &run)
        && (Some(run.status) != *want || shape(run.output.as_ref()) != shape(output.as_ref()))
    {
        let got = match &run.error {
            Some(error) => format!("the error {error}"),
            None => json!(run.output).to_string(),
        };
        problems.push(format!(
            "it ended {} with {got}, not {} with {}",
            run.status.as_str(),
            want.map_or("missing", RunStatus::as_str),
            json!(output)
        ));
    }
    // A failed run may be resumed on purpose (a retry by hand); a finished one never again.
    let finished = matches!(
        status,
        Some(RunStatus::Completed | RunStatus::Compensated | RunStatus::Cancelled)
    );
    if finished && engine.resume_run(run_id).await.is_ok() {
        problems.push("a resume after its end ran it again".to_owned());
    }
    problems.extend(repeated_steps(&kit.state().ledger, run_id));
    for id in kit.runs() {
        let events = kit.journal().list_events(&id).await?;
        if let Some(failed) = events.iter().find(|e| e.kind == RunEventKind::UndoFailed) {
            problems.push(format!("undo \"{}\" failed", failed.step_key));
        }
        let followed = id != run_id && !kit.state().is_loose(&id);
        let started = kit.journal().get_run(&id).await?.filter(|_| followed);
        if let Some(run) = started.filter(|run| is_open(run.status)) {
            problems.push(format!(
                "the run it started, {id}, did not end: {}",
                run.status.as_str()
            ));
        }
    }
    Ok(FaultOutcome {
        plan: plan.to_string(),
        fault: plan.parts().0.to_owned(),
        step: kit.state().met.clone(),
        run_id: run_id.to_owned(),
        status: status.map_or("missing", RunStatus::as_str).to_owned(),
        problems,
    })
}

/// Whether a run still has something to do that needs nobody: not one that waits or is queued.
const fn is_open(status: RunStatus) -> bool {
    matches!(status, RunStatus::Running | RunStatus::Unwinding)
}

/// A step with effects whose handler ran more than once, named with its run when that is not
/// `root`. A call whose writes were rolled back does not count.
fn repeated_steps(ledger: &[(StepId, Option<Arc<AtomicBool>>)], root: &str) -> Vec<String> {
    let mut calls: BTreeMap<&StepId, usize> = BTreeMap::new();
    let stayed = |landed: &Option<Arc<AtomicBool>>| {
        landed
            .as_ref()
            .is_none_or(|landed| landed.load(Ordering::SeqCst))
    };
    for (step, _) in ledger.iter().filter(|(_, landed)| stayed(landed)) {
        *calls.entry(step).or_default() += 1;
    }
    calls
        .into_iter()
        .filter(|(_, n)| *n > 1)
        .map(|((run, key), n)| {
            if run == root {
                return format!("step \"{key}\" ran {n} times");
            }
            format!("step \"{key}\" of {run} ran {n} times")
        })
        .collect()
}
