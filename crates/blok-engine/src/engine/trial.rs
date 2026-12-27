//! Trying a workflow out while somebody writes it (BLOK-444, ADR 0073): a run that is no run of
//! the app. It is never journaled, retried nor told to the workflows that hear of failures, and no
//! metric counts it. It may stop at a step, take a step's output from a person or from an earlier
//! run instead of calling its node, and it calls what acts outside the app only where the person
//! said yes.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use blok_domain::error::CODE_TRY_STOPPED;
use blok_domain::{
    BlokError, Branch, Entry, ErrorCategory, Principal, Scope, Span, Step, UnitKind, WaitEntry,
    outside_effects, reads_only,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Engine, MAX_WORKFLOW_DEPTH, set_output, undo_key, wait_key};
use crate::context::CallOptions;
use crate::plan::RunPlan;
use crate::redact::REDACTED;
use crate::run_trace::{keep_given, next_run_id};

/// Steps that act outside the app wait for a yes: `details.effects` says which.
pub const CODE_NEEDS_CONFIRMATION: &str = "needs_confirmation";
/// A step named in the ask is not in the workflow.
pub const CODE_UNKNOWN_STEP: &str = "unknown_step";

const NODE: &str = "engine";
/// How the id of a try begins.
const TRY: &str = "try_";
/// Nodes whose only effect is the project database, but whose row makes other work run.
const START_WORK: [&str; 3] = [
    crate::nodes::enqueue::ID,
    crate::nodes::stream_append::ID,
    crate::nodes::stream_append_batch::ID,
];

/// Whether a run was somebody trying a workflow out, by its id.
#[must_use]
pub fn is_try(run_id: &str) -> bool {
    run_id.starts_with(TRY)
}

/// Where an output came from, when its node was not called for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Given {
    /// A person fixed it.
    Pinned,
    /// An earlier run returned it.
    Earlier,
    /// A wait for a time, which a try does not wait for.
    Skipped,
}

/// How to try a workflow out. Steps go by their path in the run (`charge`, `c1:mail`,
/// `pay:charge`), of any item of an `each`, or of one (`fan[2]`).
#[derive(Debug, Clone, Default)]
pub struct TryAsk {
    /// Stop once this step ended.
    pub until: Option<String>,
    /// Outputs a person fixed, for the steps they stand for. An event wait takes one too, as the
    /// payload of its signal.
    pub pins: BTreeMap<String, Value>,
    /// Outputs an earlier run returned.
    pub earlier: BTreeMap<String, Value>,
    /// The steps that may act outside the app.
    pub confirmed: BTreeSet<String>,
    pub auth: Option<Principal>,
}

/// Why a try stopped before its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StopWhy {
    /// It got where it was asked to stop.
    Until,
    /// The next step would act outside the app, and nobody said yes to it.
    Effect,
    /// The next step waits for an event, and no payload was given.
    Event,
    /// The next step reads a secret the earlier run no longer has.
    Secret,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Stop {
    pub at: String,
    pub why: StopWhy,
}

/// A step that would act outside the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Outside {
    pub step: String,
    pub node: String,
    pub effects: Vec<String>,
}

/// How a try ended; its steps are in the history, under `run_id`.
#[derive(Debug)]
pub struct Tried {
    pub run_id: String,
    pub outcome: Result<Value, BlokError>,
    pub stopped: Option<Stop>,
}

/// A try under way, which every step of it carries.
#[derive(Debug, Default)]
pub struct Trial {
    until: Option<String>,
    given: BTreeMap<String, (Given, Value)>,
    confirmed: BTreeSet<String>,
    stopped: Mutex<Option<Stop>>,
}

impl Trial {
    fn new(ask: TryAsk) -> Self {
        let earlier = ask.earlier.into_iter();
        let mut given: BTreeMap<String, (Given, Value)> = earlier
            .map(|(path, value)| (path, (Given::Earlier, value)))
            .collect();
        let pins = ask.pins.into_iter();
        given.extend(pins.map(|(path, value)| (path, (Given::Pinned, value))));
        Self {
            until: ask.until.as_deref().map(any_item),
            given,
            confirmed: ask.confirmed.iter().map(|path| any_item(path)).collect(),
            stopped: Mutex::default(),
        }
    }

    /// Whether the step at `path`, or an item of it, was not called.
    fn gave(&self, path: &str) -> bool {
        let item = format!("{path}[");
        self.given.contains_key(path) || self.given.keys().any(|key| key.starts_with(&item))
    }

    /// Whether the try ends with the entry at `key`: it is the step to stop at, or holds it. A
    /// step its `if` left out, or in a branch not taken, ends the try all the same.
    fn ends_with(&self, key: &str) -> bool {
        let Some(until) = &self.until else {
            return false;
        };
        let key = any_item(key);
        until
            .strip_prefix(key.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(':'))
    }

    /// The error that ends the try after the entry at `key`, if it ends there.
    pub(super) fn after(&self, key: &str) -> Result<(), BlokError> {
        if self.ends_with(key) {
            let at = self.until.as_deref().unwrap_or(key);
            return Err(self.stop(at, StopWhy::Until));
        }
        Ok(())
    }

    /// Ends the try at `at`; of branches side by side, the first one to stop says why.
    fn stop(&self, at: &str, why: StopWhy) -> BlokError {
        self.held().get_or_insert_with(|| Stop {
            at: at.to_owned(),
            why,
        });
        let message = format!("The try stopped at \"{at}\".");
        BlokError::new(CODE_TRY_STOPPED, message, NODE, ErrorCategory::Conflict)
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Option<Stop>> {
        self.stopped.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// `path` as every item of its `each` steps has it: `fan[2]:charge` is `fan:charge`.
fn any_item(path: &str) -> String {
    let part = |part: &str| part.split('[').next().unwrap_or_default().to_owned();
    let parts: Vec<String> = path.split(':').map(part).collect();
    parts.join(":")
}

/// What `step` does outside the app when it calls the node of `contract`.
fn acts_outside(step: &Step, contract: &blok_domain::NodeContract) -> Vec<String> {
    if reads_only(step) {
        return Vec::new();
    }
    let mut effects = outside_effects(step, contract);
    effects.retain(|effect| effect != "kv");
    if START_WORK.contains(&contract.id.as_str()) {
        effects.push("queue".to_owned());
    }
    // Another database, or a service its effects forgot to name.
    let elsewhere = !step.connect.is_empty() || !step.sealed.is_empty();
    if effects.is_empty() && elsewhere && contract.leaves_a_change() {
        effects.push("connection".to_owned());
    }
    effects
}

fn holds_lost_secret(value: &Value) -> bool {
    match value {
        Value::String(text) => text.contains(REDACTED),
        Value::Array(items) => items.iter().any(holds_lost_secret),
        Value::Object(map) => map.values().any(holds_lost_secret),
        _ => false,
    }
}

impl Engine {
    /// Tries the workflow `id` out on `input`, the request as its steps read it. Nothing runs when
    /// the ask names a step the workflow does not have, or when a step on the way would act
    /// outside the app and is not `confirmed` (`needs_confirmation`, with the list).
    pub async fn try_out(&self, id: &str, input: Value, ask: TryAsk) -> Result<Tried, BlokError> {
        let plan = self.plan(id).ok_or_else(|| {
            let message = format!("The app has no workflow {id}.");
            BlokError::new("workflow_not_found", message, NODE, ErrorCategory::NotFound)
        })?;
        let named: Vec<String> = ask.until.iter().chain(ask.pins.keys()).cloned().collect();
        let auth = ask.auth.clone();
        let trial = Arc::new(Trial::new(ask));
        self.may_try(plan, &trial, &named)?;
        let run_id = next_run_id(self.clock.now_ms()).replacen("run_", TRY, 1);
        let options = CallOptions {
            run_id: Some(run_id.clone()),
            auth,
            trial: Some(Arc::clone(&trial)),
            hears_error: true,
            ..CallOptions::default()
        };
        let outcome = self.call_with_options(id, input, options).await;
        let stopped = trial.held().take();
        Ok(Tried {
            run_id,
            outcome,
            stopped,
        })
    }

    fn may_try(&self, plan: &RunPlan, trial: &Trial, named: &[String]) -> Result<(), BlokError> {
        let mut way = Way::new(self, plan, trial);
        way.workflow(plan.root(), "", 0);
        let unknown = |path: &&String| !way.paths.contains(&any_item(path));
        if let Some(path) = named.iter().find(unknown) {
            let message = format!("The workflow has no step \"{path}\".");
            let err = BlokError::new(CODE_UNKNOWN_STEP, message, NODE, ErrorCategory::Validation);
            return Err(err.with_details(json!({ "step": path })));
        }
        let effects = way.outside;
        if effects.iter().all(|o| trial.confirmed.contains(&o.step)) {
            return Ok(());
        }
        let steps: Vec<&str> = effects.iter().map(|o| o.step.as_str()).collect();
        let message = format!(
            "This would act outside the app: {}. Say yes to these steps, or fix what they return.",
            steps.join(", ")
        );
        let category = ErrorCategory::Conflict;
        let err = BlokError::new(CODE_NEEDS_CONFIRMATION, message, NODE, category);
        Err(err.with_details(json!({ "effects": effects })))
    }

    /// Whether a try takes the step's output from elsewhere: the step then shows in the run
    /// without its node being called.
    pub(super) fn take_given(
        &self,
        wf_id: &str,
        step: &Step,
        scope: &mut Scope,
        options: &CallOptions,
    ) -> bool {
        let path = undo_key(options, &step.name);
        let Some((given, output)) = options.trial.as_ref().and_then(|t| t.given.get(&path)) else {
            return false;
        };
        let at = (step.name.as_str(), path.as_str());
        self.show_given(wf_id, &step.node, at, options, (*given, output));
        set_output(step, scope, output.clone(), Vec::new());
        scope.alias("prev", &step.name);
        true
    }

    /// What stands for one call of a step in a try, if anything does. It stops the try before a
    /// call that would act outside the app without a yes (a way [`Self::may_try`] did not
    /// foresee), or that would be given what the earlier run lost.
    pub(super) fn instead(
        &self,
        wf_id: &str,
        step: &Step,
        (key, path): (&str, &str),
        input: &Value,
        options: &CallOptions,
    ) -> Result<Option<Value>, BlokError> {
        let Some(trial) = &options.trial else {
            return Ok(None);
        };
        if let Some((given, output)) = trial.given.get(path) {
            self.show_given(wf_id, &step.node, (key, path), options, (*given, output));
            return Ok(Some(output.clone()));
        }
        if holds_lost_secret(input) {
            return Err(trial.stop(path, StopWhy::Secret));
        }
        let node = self.nodes.get(&step.node);
        let acts = node.is_some_and(|node| !acts_outside(step, node.contract()).is_empty());
        if acts && !trial.confirmed.contains(&any_item(path)) {
            return Err(trial.stop(path, StopWhy::Effect));
        }
        Ok(None)
    }

    fn show_given(
        &self,
        wf_id: &str,
        node: &str,
        (key, path): (&str, &str),
        options: &CallOptions,
        (given, value): (Given, &Value),
    ) {
        self.spans.record(Span {
            id: node.to_owned(),
            kind: UnitKind::Node,
            parent: Some(wf_id.to_owned()),
            key: Some(key.to_owned()),
            ms: 0.0,
            attempts: 0,
            ok: true,
            error: None,
            path: Some(path.to_owned()),
            within: options.within.clone(),
            branch: options.branch.as_deref().map(str::to_owned),
        });
        keep_given(given, value);
    }

    /// Whether a try passed the wait without waiting: with the payload fixed for its event, or
    /// with nothing for a time.
    pub(super) fn wait_given(
        &self,
        wf_id: &str,
        key: &str,
        wait: &WaitEntry,
        scope: &mut Scope,
        options: &CallOptions,
    ) -> Result<bool, BlokError> {
        let Some(trial) = &options.trial else {
            return Ok(false);
        };
        let (given, payload) = match trial.given.get(key) {
            Some((given, payload)) => (*given, payload.clone()),
            None if wait.wait.event.is_some() => return Err(trial.stop(key, StopWhy::Event)),
            None => (Given::Skipped, Value::Null),
        };
        let output = json!({ "payload": payload, "at": self.clock.now_ms(), "timedOut": false });
        self.show_given(wf_id, "wait", (key, key), options, (given, &output));
        if let Some(name) = &wait.name {
            scope.set(name, output);
        }
        Ok(true)
    }
}

/// The step's undo, unless a try took its output from elsewhere: what an earlier run did is not
/// this one's to undo.
pub(super) fn to_undo<'a>(step: &'a Step, options: &CallOptions) -> Option<&'a Vec<Entry>> {
    let given = |trial: &Arc<Trial>| trial.gave(&undo_key(options, &step.name));
    let undo = step.undo.as_ref()?;
    (!options.trial.as_ref().is_some_and(given)).then_some(undo)
}

/// The way a try would go: the steps it may call that act outside the app, as far as the
/// workflow's text tells, and the paths of all its steps.
struct Way<'a> {
    engine: &'a Engine,
    plan: &'a RunPlan,
    trial: &'a Trial,
    outside: Vec<Outside>,
    paths: BTreeSet<String>,
    /// The step to stop at was passed: what follows is only named.
    over: bool,
}

impl<'a> Way<'a> {
    const fn new(engine: &'a Engine, plan: &'a RunPlan, trial: &'a Trial) -> Self {
        Self {
            engine,
            plan,
            trial,
            outside: Vec::new(),
            paths: BTreeSet::new(),
            over: false,
        }
    }

    fn workflow(&mut self, id: &str, prefix: &str, depth: u32) {
        let plan = self.plan;
        if depth <= MAX_WORKFLOW_DEPTH
            && let Some(workflow) = plan.definition(id)
        {
            self.entries(&workflow.steps, prefix, depth);
        }
    }

    fn entries(&mut self, entries: &[Entry], prefix: &str, depth: u32) {
        for (idx, entry) in entries.iter().enumerate() {
            let options = CallOptions {
                step_key_prefix: (!prefix.is_empty()).then(|| prefix.to_owned()),
                ..CallOptions::default()
            };
            self.entry(entry, idx, &options, depth);
        }
    }

    /// An entry under the engine's own step keys.
    fn entry(&mut self, entry: &Entry, idx: usize, at: &CallOptions, depth: u32) {
        let key = entry_key(entry, idx, at);
        match entry {
            Entry::Conditions { conditions } => {
                let was = self.over;
                let mut over = was;
                for branch in conditions {
                    let (Branch::If { steps, .. } | Branch::Else { steps }) = branch;
                    self.over = was;
                    self.entries(steps, &key, depth);
                    over |= self.over;
                }
                self.over = over;
            }
            Entry::Parallel { parallel } => {
                let was = self.over;
                let mut over = was;
                let inside = CallOptions {
                    step_key_prefix: Some(key.clone()),
                    ..CallOptions::default()
                };
                for (branch, one) in parallel.iter().enumerate() {
                    let positioned = self.plan.branch_keys() || matches!(one, Entry::Wait(_));
                    self.over = was;
                    self.entry(one, if positioned { branch } else { 0 }, &inside, depth);
                    over |= self.over;
                }
                self.over = over;
            }
            Entry::Transaction(block) => self.entries(&block.steps, &key, depth),
            Entry::Wait(_) => {
                self.paths.insert(key.clone());
            }
            Entry::Step(step) => self.step(step, &key, at, depth),
            Entry::Fail(_) => {}
        }
        self.over |= !key.is_empty() && self.trial.ends_with(&key);
    }

    fn step(&mut self, step: &Step, path: &str, at: &CallOptions, depth: u32) {
        self.paths.insert(path.to_owned());
        let prefix = at.step_key_prefix.as_deref().unwrap_or_default();
        let was = self.over;
        // What is given calls nothing, nor what it would call.
        self.over |= step.off || self.trial.gave(path);
        if let Some(node) = self.engine.nodes.get(&step.node) {
            let effects = acts_outside(step, node.contract());
            if !effects.is_empty() && !self.over {
                self.outside.push(Outside {
                    step: path.to_owned(),
                    node: step.node.clone(),
                    effects,
                });
            }
        } else {
            self.workflow(&step.node, path, depth + 1);
        }
        if let Some(undo) = &step.undo {
            let segment = format!("undo:{}", step.name);
            let prefix = if prefix.is_empty() {
                segment
            } else {
                format!("{prefix}:{segment}")
            };
            self.entries(undo, &prefix, depth);
        }
        if let Some(on_error) = &step.on_error {
            self.entries(on_error, prefix, depth);
        }
        self.over = was;
    }
}

/// The key of the entry at position `idx`, as the engine makes it; empty for a `fail`.
pub(super) fn entry_key(entry: &Entry, idx: usize, options: &CallOptions) -> String {
    match entry {
        Entry::Conditions { .. } => undo_key(options, &format!("c{idx}")),
        Entry::Parallel { .. } => undo_key(options, &format!("p{idx}")),
        Entry::Transaction(_) => undo_key(options, &format!("t{idx}")),
        Entry::Wait(wait) => wait_key(options, wait, idx),
        Entry::Step(step) => undo_key(options, &step.name),
        Entry::Fail(_) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_try_ends_with_the_step_asked_for_or_the_block_that_holds_it() {
        let trial = Trial::new(TryAsk {
            until: Some("fan[2]:c1:mail".to_owned()),
            ..TryAsk::default()
        });
        for key in ["fan", "fan[0]:c1", "fan[7]:c1:mail"] {
            assert!(trial.ends_with(key), "{key}");
        }
        for key in ["fa", "fan:c", "fan:c1:mail2", "fan:c1:mail:charge"] {
            assert!(!trial.ends_with(key), "{key}");
        }
    }
}
