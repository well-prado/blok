//! The steps of one run, in the order its workflow has them: what the journal, the events and the
//! spans say about each, and the ones that never ran.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound::{Included, Unbounded};

use blok_domain::error::CODE_WORKFLOW_SUSPENDED;
use blok_domain::{Branch, Entry, Step, Workflow};
use blok_engine::{
    CODE_WAIT_TIMEOUT, Given, MAX_WORKFLOW_DEPTH, RunEvent, RunEventKind, RunPlan, Signal,
    StepValues, TraceSpan,
};
use serde::Serialize;
use serde_json::{Value, json};

use super::run::kept;

/// Steps answered of one run; an `each` over a long list may have more.
const MAX_STEPS: usize = 2_000;
/// What the journal adds to a step's key for the error its `catch` took.
const CAUGHT: &str = "~caught";
/// And to a wait's key when its time ran out and the run went on.
const TIMED_OUT: &str = ":timed-out";
/// The journal's mark of a committed `transaction` block; no step.
const COMMITTED: &str = "__committed";
/// Where a `run/start@1` step waits for its child: a row of the engine's, not a step.
const CHILD: &str = ".child";

/// All that is known about a run's steps.
pub(super) struct Facts<'a> {
    pub run_id: &'a str,
    pub root: &'a str,
    /// What the run executed; `None` when neither its plan nor its workflow is there any more.
    pub plan: Option<&'a RunPlan>,
    /// The journal's step outputs, by step path; `None` for a run without a journal.
    pub outputs: Option<&'a [(String, Value)]>,
    pub events: &'a [RunEvent],
    pub spans: &'a [TraceSpan],
    /// The wait the run is suspended at.
    pub waiting_at: Option<&'a str>,
    pub open: bool,
    /// The run's own error code.
    pub error: Option<&'a str>,
    /// The signals its waits took, by wait path.
    pub signals: &'a [(String, Signal)],
    pub now_ms: u64,
}

/// What a step path is, by its workflow.
#[derive(Clone, Copy)]
enum What<'a> {
    Step {
        node: Option<&'a str>,
        /// The run's workflow had it turned off.
        off: bool,
    },
    Wait {
        event: Option<&'a str>,
    },
    /// A step of another step's `undo`.
    Undo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum StepState {
    Succeeded,
    Failed,
    Running,
    Waiting,
    /// It started and the run ended with no word of how it finished.
    Interrupted,
    /// Its `if` left it out, a branch not taken, or the run stopped before it.
    NotRun,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct StepView {
    /// Its place in the run, the same on every replay: `charge`, `pay:charge`, `fan[1]`.
    pub(super) path: String,
    /// Its JSON pointer in the definition of its workflow, as in `/workflows/:id`: two branches
    /// may hold steps of one `path`. The steps of an undo have none.
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<String>,
    /// `step`, `wait` or, inside another step's undo, `undo`.
    pub(super) kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) node: Option<String>,
    pub(super) state: StepState,
    /// It did not run because the workflow has it turned off.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    off: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    started_at_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_ms: Option<f64>,
    attempts: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    /// The text of its error.
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    /// Its `catch` took the error and the run went on.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    caught: bool,
    /// Its node was not called: a try took its output from a person (`pinned`), from an earlier
    /// run (`earlier`), or did not wait (`skipped`).
    #[serde(skip_serializing_if = "Option::is_none")]
    given: Option<Given>,
    /// `{ kept, value?, why? }`: what it was given.
    input: Value,
    /// The same, of what it returned; of an event wait, `{ payload, at }` of its signal.
    pub(super) output: Value,
    /// When a wait is due; without it, it waits for its event alone.
    #[serde(skip_serializing_if = "Option::is_none")]
    until_ms: Option<u64>,
    /// The event it waits for.
    #[serde(skip_serializing_if = "Option::is_none")]
    event: Option<String>,
    /// `running`, `done` or `failed`, once its undo started.
    #[serde(skip_serializing_if = "Option::is_none")]
    undo: Option<&'static str>,
    /// The run its `run/start@1` started.
    #[serde(skip_serializing_if = "Option::is_none")]
    child_run_id: Option<String>,
}

impl StepView {
    /// What is known under its path is of another branch's step.
    fn pass_by(&mut self) {
        self.state = StepState::NotRun;
        self.attempts = 0;
        self.child_run_id = None;
    }

    /// A wait that began and ended at `end`: a signal sent before the run came to it ends it at once.
    fn until(&mut self, end: Option<u64>) {
        let took = self.started_at_ms.zip(end);
        self.duration_ms = took.map(|(start, end)| (ms(end) - start).max(0.0));
    }
}

/// What was recorded under one step path.
#[derive(Default)]
struct Record<'a> {
    output: Option<&'a Value>,
    /// When the journal took its output.
    finished_at_ms: Option<u64>,
    caught: bool,
    /// A wait's row for the end of its time, when the run went on after it.
    timed_out: Option<&'a Value>,
    events: Vec<&'a RunEvent>,
    spans: Vec<&'a TraceSpan>,
}

/// The run's steps, at most [`MAX_STEPS`], and whether there are more.
pub(super) fn view(facts: &Facts<'_>) -> (Vec<StepView>, bool) {
    let mut walk = Walk {
        facts,
        records: records(facts),
        seen: BTreeSet::new(),
        steps: Vec::new(),
    };
    if let Some(root) = facts.workflow(facts.root) {
        let at = At {
            pointer: "/steps",
            ..At::default()
        };
        walk.entries(&root.steps, at, 0);
    }
    walk.others();
    let more = walk.steps.len() > MAX_STEPS;
    walk.steps.truncate(MAX_STEPS);
    (walk.steps, more)
}

fn records<'a>(facts: &Facts<'a>) -> BTreeMap<&'a str, Record<'a>> {
    let mut found: BTreeMap<&str, Record<'_>> = BTreeMap::new();
    for (key, output) in facts.outputs.unwrap_or_default() {
        if let Some(wait) = key.strip_suffix(TIMED_OUT) {
            found.entry(wait).or_default().timed_out = Some(output);
            continue;
        }
        match key.strip_suffix(CAUGHT) {
            Some(step) => found.entry(step).or_default().caught = true,
            // Any other `~` is how the run went at a condition or a list (ADR 0083).
            None if key.contains('~') || key.ends_with(COMMITTED) || key.ends_with(CHILD) => {}
            None => found.entry(key).or_default().output = Some(output),
        }
    }
    // A step's success is its output's row, which the journal also lists as an event.
    for event in facts.events {
        let key = event.step_key.as_str();
        if event.kind == RunEventKind::Succeeded {
            if let Some(step) = found.get_mut(key) {
                step.finished_at_ms = Some(event.at_ms);
            }
        } else {
            found.entry(key).or_default().events.push(event);
        }
    }
    for span in facts.spans {
        if let Some(path) = &span.span.path {
            found.entry(path).or_default().spans.push(span);
        }
    }
    found
}

/// Where an entry, or a list of them, is.
#[derive(Clone, Copy, Default)]
struct At<'p> {
    /// What the paths of its steps begin with, blocks included: `pay:c1`.
    prefix: &'p str,
    /// The same without the blocks, `pay`: the engine names an undo by the step alone.
    call: &'p str,
    /// Its JSON pointer in its workflow's definition, the name `/workflows/:id` gives its block.
    pointer: &'p str,
    /// How many `conditions` blocks it is in.
    nested: usize,
    /// It is in a branch the run did not take, though the one it took has steps of these names.
    passed_by: bool,
}

struct Walk<'a, 'f> {
    facts: &'f Facts<'a>,
    records: BTreeMap<&'a str, Record<'a>>,
    seen: BTreeSet<&'a str>,
    steps: Vec<StepView>,
}

impl<'a> Walk<'a, '_> {
    fn entries(&mut self, entries: &'a [Entry], at: At<'_>, depth: u32) {
        for (idx, entry) in entries.iter().enumerate() {
            let pointer = format!("{}/{idx}", at.pointer);
            let at = At {
                pointer: &pointer,
                ..at
            };
            self.entry(entry, idx, at, depth);
        }
    }

    /// The engine's own step keys: a block adds its kind and position to the ones inside it
    /// (`c3:yes`), and a branch of a `parallel` takes its position, except a block's in a plan
    /// without `branch_keys`.
    fn entry(&mut self, entry: &'a Entry, idx: usize, at: At<'_>, depth: u32) {
        match entry {
            Entry::Conditions { conditions } => self.conditions(conditions, idx, at, depth),
            Entry::Parallel { parallel } => {
                let inside = join(at.prefix, &format!("p{idx}"));
                let own = self.facts.plan.is_some_and(RunPlan::branch_keys);
                for (branch, one) in parallel.iter().enumerate() {
                    let positioned = own || matches!(one, Entry::Wait(_));
                    let idx = if positioned { branch } else { 0 };
                    let pointer = format!("{}/parallel/{branch}", at.pointer);
                    let at = At {
                        prefix: &inside,
                        pointer: &pointer,
                        ..at
                    };
                    self.entry(one, idx, at, depth);
                }
            }
            Entry::Transaction(block) => {
                let at = At {
                    prefix: &join(at.prefix, &format!("t{idx}")),
                    pointer: &format!("{}/steps", at.pointer),
                    ..at
                };
                self.entries(&block.steps, at, depth);
            }
            Entry::Wait(wait) => {
                let name = wait.name.clone().unwrap_or_else(|| format!("__wait:{idx}"));
                let event = wait.wait.event.as_deref();
                self.push(&join(at.prefix, &name), What::Wait { event }, at);
            }
            Entry::Step(step) => self.step(step, at, depth),
            Entry::Fail(_) => {}
        }
    }

    /// Each branch of a block: their steps have one prefix, so where two branches name a step
    /// alike, what ran is the taken branch's.
    fn conditions(&mut self, branches: &'a [Branch], idx: usize, at: At<'_>, depth: u32) {
        let inside = join(at.prefix, &format!("c{idx}"));
        let taken = self.taken(&inside, at.nested);
        for (branch, one) in branches.iter().enumerate() {
            let (steps, key) = match one {
                Branch::If { steps, .. } => (steps, "steps"),
                Branch::Else { steps } => (steps, "else"),
            };
            let at = At {
                prefix: &inside,
                pointer: &format!("{}/conditions/{branch}/{key}", at.pointer),
                nested: at.nested + 1,
                passed_by: at.passed_by || taken.is_some_and(|taken| taken != branch),
                ..at
            };
            self.entries(steps, at, depth);
        }
    }

    /// The branch the run took in the block at `inside`, as the spans of the steps in it say; none
    /// when no step in it left a span (a wait alone, or a run from before BLOK said it).
    fn taken(&self, inside: &str, nested: usize) -> Option<usize> {
        let open = format!("{inside}:");
        let from = self
            .records
            .range::<str, _>((Included(open.as_str()), Unbounded));
        let mut spans = from
            .take_while(|(key, _)| key.starts_with(&open))
            .flat_map(|(_, record)| &record.spans);
        spans.find_map(|span| {
            let taken = span.span.branch.as_deref()?;
            taken.split('.').nth(nested)?.parse().ok()
        })
    }

    /// A step, each item of its `each`, the steps of the workflow it calls, and its `onError`.
    fn step(&mut self, step: &'a Step, at: At<'_>, depth: u32) {
        let own = join(at.prefix, &step.name);
        let mut paths = vec![own.clone()];
        if step.each.is_some() && !at.passed_by {
            let items = self.items(&own);
            if !items.is_empty() {
                paths = items;
            }
        }
        for path in paths {
            if self.steps.len() > MAX_STEPS {
                return;
            }
            let ran = self.push(
                &path,
                What::Step {
                    node: Some(&step.node),
                    off: step.off,
                },
                at,
            );
            if ran {
                self.undone(&path, &join(at.call, &step.name));
            }
            let called = self.facts.workflow(&step.node);
            if let Some(called) = called.filter(|_| ran && depth < MAX_WORKFLOW_DEPTH) {
                let inside = At {
                    prefix: &path,
                    call: &path,
                    pointer: "/steps",
                    ..at
                };
                self.entries(&called.steps, inside, depth + 1);
            }
        }
        if let Some(on_error) = &step.on_error {
            let at = At {
                pointer: &format!("{}/onError", at.pointer),
                ..at
            };
            self.entries(on_error, at, depth);
        }
    }

    /// Gives the step at `path`, the last one pushed, the undo recorded under `named`, when a block
    /// around it tells the two apart, or it is an item of an `each`, which is undone once, as a whole.
    fn undone(&mut self, path: &str, named: &str) {
        let recorded = self.records.get_key_value(named);
        let Some((key, record)) = recorded.filter(|_| path != named) else {
            return;
        };
        let undo = record.events.iter().rev().find_map(|e| undo(e.kind));
        if let Some(step) = self.steps.last_mut().filter(|_| undo.is_some()) {
            step.undo = undo;
            self.seen.insert(key);
        }
    }

    /// The recorded items of the `each` step `path` (`path[0]`, `path[1]`, ...), in number order.
    fn items(&self, path: &str) -> Vec<String> {
        let open = format!("{path}[");
        let number = |key: &str| key.strip_prefix(&open)?.split_once(']')?.0.parse().ok();
        let from = self
            .records
            .range::<str, _>((Included(open.as_str()), Unbounded));
        let ours = from.take_while(|(key, _)| key.starts_with(&open));
        let numbers: BTreeSet<usize> = ours.filter_map(|(key, _)| number(key)).collect();
        numbers.iter().map(|i| format!("{path}[{i}]")).collect()
    }

    /// Adds the step at `path`; whether anything was recorded of it or of a step inside it.
    fn push(&mut self, path: &str, what: What<'_>, at: At<'_>) -> bool {
        let pointer = Some(at.pointer.to_owned());
        if at.passed_by {
            let mut step = self.facts.step(path, what, &Record::default(), false);
            step.pass_by();
            self.steps.push(StepView {
                at: pointer,
                ..step
            });
            return false;
        }
        let record = self.records.get_key_value(path);
        if let Some((key, _)) = record {
            self.seen.insert(key);
        }
        let inside = format!("{path}:");
        let mut after = self
            .records
            .range::<str, _>((Included(inside.as_str()), Unbounded));
        let within = after
            .next()
            .is_some_and(|(key, _)| key.starts_with(&inside));
        let empty = Record::default();
        let found = record.map_or(&empty, |(_, record)| record);
        let step = self.facts.step(path, what, found, within);
        let ran = step.state != StepState::NotRun;
        self.steps.push(StepView {
            at: pointer,
            ..step
        });
        ran
    }

    /// What ran without being in the workflow's own order: the steps of undos.
    fn others(&mut self) {
        for (path, record) in &self.records {
            if !self.seen.contains(path) && self.steps.len() <= MAX_STEPS {
                let in_undo = path.split(':').any(|segment| segment == "undo");
                let what = if in_undo {
                    What::Undo
                } else {
                    What::Step {
                        node: None,
                        off: false,
                    }
                };
                let step = self.facts.step(path, what, record, false);
                self.steps.push(step);
            }
        }
    }
}

impl<'a> Facts<'a> {
    fn workflow(&self, id: &str) -> Option<&'a Workflow> {
        self.plan.and_then(|plan| plan.definition(id))
    }

    fn step(&self, path: &str, what: What<'_>, record: &Record<'_>, within: bool) -> StepView {
        let span = telling(&record.spans);
        let values = values_of(&record.spans, span);
        let (kind, node) = match what {
            What::Step { node, .. } => ("step", node),
            What::Wait { .. } => ("wait", None),
            What::Undo => ("undo", None),
        };
        let node = match what {
            What::Wait { .. } => None,
            _ => node.or_else(|| span.map(|s| s.span.id.as_str())),
        };
        let mut view = StepView {
            path: path.to_owned(),
            at: None,
            kind,
            node: node.map(str::to_owned),
            state: self.state(path, record, span, within),
            off: matches!(what, What::Step { off: true, .. }),
            started_at_ms: started(record),
            duration_ms: duration(record, span),
            attempts: attempts(record, span),
            error: None,
            caught: record.caught,
            given: values.and_then(|v| v.given),
            input: of_values(values, |v| v.input.as_ref()),
            output: match record.output {
                Some(output) => kept(Some(output.clone())),
                None => of_values(values, |v| v.output.as_ref()),
            },
            message: None,
            until_ms: None,
            event: None,
            undo: record.events.iter().rev().find_map(|e| undo(e.kind)),
            child_run_id: None,
        };
        if let What::Wait { event } = what {
            self.wait(event, record, &mut view);
        }
        if view.state == StepState::NotRun {
            view.attempts = 0;
        } else if node == Some("run/start@1") {
            view.child_run_id = Some(format!("{}:{path}", self.run_id));
        }
        if view.state == StepState::Failed && view.kind != "wait" {
            view.error = error(record, span);
            view.message = values.and_then(|v| v.message.clone());
        }
        view
    }

    fn state(
        &self,
        path: &str,
        record: &Record<'_>,
        span: Option<&TraceSpan>,
        within: bool,
    ) -> StepState {
        if self.waits_in(path) {
            return StepState::Waiting;
        }
        if record.caught {
            return StepState::Failed;
        }
        if record.output.is_some() || span.is_some_and(|s| s.span.ok) {
            return StepState::Succeeded;
        }
        let failed_span = span.is_some_and(|s| !suspended(s));
        let last = record.events.iter().rev().find(|e| {
            use RunEventKind::{Failed, NotRun, Started};
            matches!(e.kind, Started | Failed | NotRun)
        });
        match last.map(|e| e.kind) {
            Some(RunEventKind::Failed | RunEventKind::NotRun) => StepState::Failed,
            None if failed_span => StepState::Failed,
            None if span.is_none() && !within => StepState::NotRun,
            _ if self.open => StepState::Running,
            _ if failed_span => StepState::Failed,
            _ => StepState::Interrupted,
        }
    }

    /// Whether the run is suspended at `path` or inside it.
    fn waits_in(&self, path: &str) -> bool {
        self.waiting_at.is_some_and(|at| {
            let rest = at.strip_prefix(path);
            rest.is_some_and(|rest| rest.is_empty() || rest == CHILD || rest.starts_with(':'))
        })
    }

    /// A wait's row holds when it is due, written once it is reached; an event wait passed when a
    /// signal was taken in its name, and its output is that signal.
    fn wait(&self, event: Option<&str>, record: &Record<'_>, view: &mut StepView) {
        view.attempts = 1;
        view.event = event.map(str::to_owned);
        // Only a try leaves a wait without a row.
        let Some(row) = record.output else {
            return;
        };
        // The row was written as the wait began.
        view.started_at_ms = record.finished_at_ms.map(ms);
        view.output = kept(None);
        view.until_ms = row.get("until").and_then(Value::as_u64);
        if let Some((_, signal)) = self.signals.iter().find(|(key, _)| *key == view.path) {
            view.state = StepState::Succeeded;
            view.output = kept(Some(
                json!({ "payload": signal.payload, "at": signal.at_ms, "timedOut": false }),
            ));
            view.until(Some(signal.at_ms));
            return;
        }
        if let Some(late) = record.timed_out {
            view.state = StepState::Succeeded;
            view.output = kept(Some(
                json!({ "payload": null, "at": late["at"], "timedOut": true }),
            ));
            view.until(late["at"].as_u64());
            return;
        }
        let due = view.until_ms.is_some_and(|at| at <= self.now_ms);
        view.state = match () {
            () if self.waits_in(&view.path) => StepState::Waiting,
            () if event.is_none() && (due || view.until_ms.is_none()) => StepState::Succeeded,
            () if self.open => StepState::Waiting,
            () if due && self.error.is_some_and(|e| e.starts_with(CODE_WAIT_TIMEOUT)) => {
                StepState::Failed
            }
            () => StepState::Interrupted,
        };
        if view.state == StepState::Failed {
            view.error = Some(CODE_WAIT_TIMEOUT.to_owned());
        }
        if matches!(view.state, StepState::Failed | StepState::Succeeded) {
            view.until(view.until_ms);
        }
    }
}

/// The span that tells the step's own work: its first success, for a replay reads a finished step
/// back from the journal and records a span of no time; without one, its last failure, and last
/// one that only suspended.
fn telling<'a>(spans: &[&'a TraceSpan]) -> Option<&'a TraceSpan> {
    let first_ok = spans.iter().find(|s| s.span.ok);
    let failed = || spans.iter().rev().find(|s| !suspended(s));
    first_ok.or_else(failed).or_else(|| spans.last()).copied()
}

/// The values kept of a step: those of the span that tells its work, else the last there are (a
/// replay's, which are the same).
fn values_of<'a>(spans: &[&'a TraceSpan], span: Option<&'a TraceSpan>) -> Option<&'a StepValues> {
    let of = |span: &'a TraceSpan| span.values.as_deref();
    span.and_then(of)
        .or_else(|| spans.iter().rev().find_map(|span| of(span)))
}

/// One of the values kept of a call, or that it was too large to keep.
pub(super) fn of_values(
    values: Option<&StepValues>,
    pick: impl Fn(&StepValues) -> Option<&Value>,
) -> Value {
    match values {
        Some(StepValues {
            not_stored: Some(sizes),
            ..
        }) => json!({ "kept": false, "why": "never_store", "sizes": sizes }),
        Some(values) => match pick(values) {
            None if values.too_large => json!({ "kept": false, "why": "too_large" }),
            value => kept(value.cloned()),
        },
        None => kept(None),
    }
}

/// A step that called a workflow which waits ends each time the run suspends, without failing.
fn suspended(span: &TraceSpan) -> bool {
    span.span.error.as_deref() == Some(CODE_WORKFLOW_SUSPENDED)
}

#[allow(clippy::cast_precision_loss)]
const fn ms(at: u64) -> f64 {
    at as f64
}

/// A span is recorded as its work ends.
fn span_start(span: &TraceSpan) -> f64 {
    ms(span.recorded_at_ms) - span.span.ms
}

/// When the step first started: its first `started` event, else its first span.
fn started(record: &Record<'_>) -> Option<f64> {
    let event = record
        .events
        .iter()
        .find(|e| e.kind == RunEventKind::Started);
    event
        .map(|e| ms(e.at_ms))
        .or_else(|| record.spans.first().map(|s| span_start(s)))
}

/// How long the step took: its span; over suspensions, from its first start to its end; and by
/// the journal when the span that did the work was lost with its process and a replay's is left.
fn duration(record: &Record<'_>, span: Option<&TraceSpan>) -> Option<f64> {
    let since_start = |end: f64| started(record).map(|at| (end - at).max(0.0));
    let span = span.filter(|s| !suspended(s))?;
    match record.finished_at_ms {
        Some(at) if span_start(span) > ms(at) => since_start(ms(at)),
        _ if record.spans.iter().any(|s| suspended(s)) => since_start(ms(span.recorded_at_ms)),
        _ => Some(span.span.ms),
    }
}

/// Starts the journal saw, without the ones whose handler was never called, or the tries inside
/// one start (a node marked idempotent), whichever is more.
fn attempts(record: &Record<'_>, span: Option<&TraceSpan>) -> usize {
    let count = |kind| record.events.iter().filter(|e| e.kind == kind).count();
    let starts = count(RunEventKind::Started).saturating_sub(count(RunEventKind::NotRun));
    let tries = span.map_or(0, |s| s.span.attempts as usize);
    starts.max(tries).max(1)
}

fn error(record: &Record<'_>, span: Option<&TraceSpan>) -> Option<String> {
    let ended = |e: &&&RunEvent| matches!(e.kind, RunEventKind::Failed | RunEventKind::NotRun);
    let event = record.events.iter().rev().find(ended);
    let code = event.and_then(|e| e.detail.clone());
    code.or_else(|| span.and_then(|s| s.span.error.clone()))
}

const fn undo(kind: RunEventKind) -> Option<&'static str> {
    match kind {
        RunEventKind::UndoStarted => Some("running"),
        RunEventKind::UndoFinished => Some("done"),
        RunEventKind::UndoFailed => Some("failed"),
        _ => None,
    }
}

fn join(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}:{name}")
    }
}
