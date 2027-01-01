//! Stored plans (ADR 0022, P0-3): a run replays the workflow it started with, not the one loaded
//! now. A plan is a workflow plus every workflow its steps reach, content-addressed by the
//! SHA-256 of its JSON, so editing a sub-workflow is a new plan too.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::Arc;

use blok_domain::never_store;
use blok_domain::{
    BlokError, Branch, DB_READ, DB_TOUCH, Entry, ErrorCategory, JsonSchema, NodeContract, Problem,
    Step, Workflow, reads_only,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::engine::MAX_WORKFLOW_DEPTH;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LoadedWorkflow {
    pub(crate) id: String,
    pub(crate) workflow: Workflow,
    pub(crate) request_shape: Option<JsonSchema>,
}

/// The workflows one run executes, fixed when it starts.
#[derive(Debug, Serialize, Deserialize)]
pub struct RunPlan {
    root: String,
    workflows: BTreeMap<String, LoadedWorkflow>,
    /// Blocks side by side in a `parallel` have step keys of their own, by the branch's
    /// position. A plan stored before that (BLOK-461) lacks it: its runs keep the keys they
    /// already wrote. Only set where two branches are blocks, so no other plan changes its hash.
    #[serde(
        default,
        rename = "branchKeys",
        skip_serializing_if = "std::ops::Not::not"
    )]
    branch_keys: bool,
    #[serde(skip)]
    hash: String,
    #[serde(skip)]
    json: String,
    /// What a run of this plan needs to be safe; a stored plan needs the journal.
    #[serde(skip)]
    keeps: Keeps,
    /// Whether a step or a workflow of it has `neverStore` (ADR 0083).
    #[serde(skip)]
    holds_back: bool,
    /// The workflows of it whose answer is stored nowhere.
    #[serde(skip)]
    answers_not_stored: BTreeSet<String>,
    /// Whether a run of it may change something, as far as its nodes say.
    #[serde(skip)]
    changes: bool,
}

/// What a run must record to be neither lost nor repeated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Keeps {
    /// It changes nothing: it runs again from the top, as a retry would.
    Nothing,
    /// Its one change is one commit on the project database, with nothing after it that can fail
    /// for a passing reason: the database already makes it all or nothing (ADR 0059).
    OneCommit,
    #[default]
    Journal,
}

/// What calling a node does, as far as a plan cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Does {
    /// Computes in the host, from its input alone, and declares no passing error.
    Computes,
    /// Changes nothing, but may read or run in a worker, so it may fail for a passing reason.
    Reads,
    /// Asks an outside service and changes nothing (`http.read`, `network.read`). Asked again it
    /// may answer otherwise, so a journaled run keeps its answer; before a run's one commit
    /// nothing was built on that answer yet, and it is a read as any other (BLOK-393).
    Asks,
    /// Writes the project database through `ctx.sql` and nothing else.
    WritesDb,
    /// Any other effect.
    Acts,
}

impl Does {
    /// `native`: a node of the engine itself, which runs in the host.
    pub(crate) fn of(contract: &NodeContract, native: bool) -> Self {
        if contract.changes_state() {
            if !contract.leaves_a_change() && !contract.writes_db() {
                return Self::Asks;
            }
            let only_db = contract
                .effects
                .iter()
                .all(|e| ["db", DB_READ, DB_TOUCH].contains(&e.as_str()));
            // A project's node with a connection may reach a service its effects forgot to name.
            return if only_db && (native || contract.connections.is_empty()) {
                Self::WritesDb
            } else {
                Self::Acts
            };
        }
        if native && contract.effects.is_empty() && contract.retryable.is_empty() {
            Self::Computes
        } else {
            Self::Reads
        }
    }

    const fn changes_state(self) -> bool {
        matches!(self, Self::Asks | Self::WritesDb | Self::Acts)
    }
}

impl RunPlan {
    /// The SHA-256 (hex) of the plan's JSON; runs store it in `blok_runs.plan_hash`.
    pub fn hash(&self) -> &str {
        &self.hash
    }

    pub fn root(&self) -> &str {
        &self.root
    }

    /// The JSON stored in `blok_workflow_plans.ir_json`.
    pub fn json(&self) -> &str {
        &self.json
    }

    /// Whether a run of this plan can do something that must not be lost or repeated: then it is
    /// journaled, so a crash resumes it; otherwise it runs again from the top, as a retry would,
    /// or (`one_commit`) journals only when nobody waits for its answer.
    pub fn durable(&self) -> bool {
        self.keeps != Keeps::Nothing
    }

    /// The most attempts a step's own `retries` gives a run of this plan; 0 when none sets it.
    pub(crate) fn step_attempts(&self) -> u32 {
        let own = |wf: &LoadedWorkflow| step_attempts(&wf.workflow.steps);
        self.workflows.values().map(own).max().unwrap_or(0)
    }

    /// Whether the run's only change is one commit on the project database (`Keeps::OneCommit`).
    pub(crate) fn one_commit(&self) -> bool {
        self.keeps == Keeps::OneCommit
    }

    /// Whether a run may meet an output that was not stored.
    pub(crate) const fn holds_back(&self) -> bool {
        self.holds_back
    }

    /// Whether what a run answers is not stored: only its caller ever has it (ADR 0083).
    #[must_use]
    pub fn answer_not_stored(&self) -> bool {
        self.holds_answer_of(&self.root)
    }

    /// The same of the workflow `id`, called by a step of it.
    pub(crate) fn holds_answer_of(&self, id: &str) -> bool {
        self.answers_not_stored.contains(id)
    }

    /// Whether a run may change something; one that only asks and reads does not.
    pub(crate) const fn changes(&self) -> bool {
        self.changes
    }

    /// Reads what `neverStore` means for its runs.
    fn note_held_back(&mut self) {
        let all = self.workflows.iter();
        let all: BTreeMap<&str, &Workflow> = all
            .map(|(id, loaded)| (id.as_str(), &loaded.workflow))
            .collect();
        self.holds_back = all.values().any(|wf| never_store::holds_back(wf));
        if self.holds_back {
            self.answers_not_stored = never_store::answers_not_stored(&all);
        }
    }

    /// Whether a block in a `parallel` takes its branch's position in its step keys.
    #[must_use]
    pub const fn branch_keys(&self) -> bool {
        self.branch_keys
    }

    /// The workflow `id` as a run of this plan executes it.
    #[must_use]
    pub fn definition(&self, id: &str) -> Option<&Workflow> {
        self.workflows.get(id).map(|loaded| &loaded.workflow)
    }

    pub(crate) fn workflow(&self, id: &str) -> Option<&LoadedWorkflow> {
        self.workflows.get(id)
    }

    /// Reads a stored plan back; `hash` is the key it was stored under.
    ///
    /// # Errors
    /// `run_plan_invalid` when this BLOK cannot read it.
    pub fn from_stored(hash: &str, json: &str) -> Result<Self, BlokError> {
        let mut plan: Self = serde_json::from_str(json).map_err(|err| {
            BlokError::new(
                "run_plan_invalid",
                format!("Stored plan {hash} cannot be read: {err}"),
                "engine",
                ErrorCategory::Internal,
            )
        })?;
        hash.clone_into(&mut plan.hash);
        json.clone_into(&mut plan.json);
        plan.changes = true;
        plan.note_held_back();
        Ok(plan)
    }

    pub(crate) fn seal(
        root: &str,
        loaded: &BTreeMap<String, LoadedWorkflow>,
        effects: &Effects<'_>,
    ) -> Self {
        let mut workflows = BTreeMap::new();
        let mut todo = vec![root.to_owned()];
        while let Some(id) = todo.pop() {
            let Some(wf) = loaded.get(&id) else { continue };
            if workflows.contains_key(&id) {
                continue;
            }
            let mut nodes = Vec::new();
            step_nodes(&wf.workflow.steps, &mut nodes);
            todo.extend(nodes.into_iter().map(ToOwned::to_owned));
            workflows.insert(id, wf.clone());
        }
        // A `GET` of `http/request@1` only asks. Elsewhere it is journaled as it always was, since a
        // run may count on its answer; a pass of a `continuous` workflow starts over instead.
        let passes = loaded.get(root).is_some_and(|wf| wf.workflow.continuous);
        let effects = &|step: &Step| match effects(&step.node) {
            Some(Does::Acts) if passes && reads_only(step) => Some(Does::Asks),
            does => does,
        };
        let changes = workflows
            .values()
            .any(|wf| needs_journal(&wf.workflow.steps, &workflows, effects));
        // A workflow it calls that only reads or computes counts as a node that reads (BLOK-383);
        // one that writes is not looked into, and its caller is journaled.
        let does = |step: &Step| match workflows.get(&step.node) {
            Some(_) => only_reads(&step.node, &workflows, effects, MAX_WORKFLOW_DEPTH)
                .then_some(Does::Reads),
            None => effects(step),
        };
        let mut wrote = false;
        let once = workflows
            .get(root)
            .is_some_and(|wf| commits_once(&wf.workflow.steps, &does, &mut wrote));
        let keeps = match (changes, once) {
            (false, _) => Keeps::Nothing,
            (true, true) => Keeps::OneCommit,
            (true, false) => Keeps::Journal,
        };
        let mut plan = Self {
            root: root.to_owned(),
            branch_keys: workflows
                .values()
                .any(|wf| blocks_side_by_side(&wf.workflow.steps)),
            workflows,
            hash: String::new(),
            json: String::new(),
            keeps,
            holds_back: false,
            answers_not_stored: BTreeSet::new(),
            changes: changes && (wrote || !once),
        };
        plan.note_held_back();
        // Serializing plain data (strings, numbers, maps) cannot fail.
        plan.json = serde_json::to_string(&plan).unwrap_or_default();
        plan.hash = Sha256::digest(plan.json.as_bytes()).iter().fold(
            String::with_capacity(64),
            |mut hex, byte| {
                let _ = write!(hex, "{byte:02x}");
                hex
            },
        );
        plan
    }
}

/// Whether a `parallel` somewhere in `entries` has two branches that are blocks themselves.
fn blocks_side_by_side(entries: &[Entry]) -> bool {
    entries.iter().any(|entry| match entry {
        Entry::Parallel { parallel } => {
            let block = |one: &&Entry| {
                matches!(
                    one,
                    Entry::Conditions { .. } | Entry::Parallel { .. } | Entry::Transaction(_)
                )
            };
            parallel.iter().filter(block).count() > 1 || blocks_side_by_side(parallel)
        }
        Entry::Conditions { conditions } => conditions.iter().any(|branch| {
            let (Branch::If { steps, .. } | Branch::Else { steps }) = branch;
            blocks_side_by_side(steps)
        }),
        Entry::Transaction(block) => blocks_side_by_side(&block.steps),
        Entry::Step(step) => {
            step.on_error.as_deref().is_some_and(blocks_side_by_side)
                || step.undo.as_deref().is_some_and(blocks_side_by_side)
        }
        Entry::Wait(_) | Entry::Fail(_) => false,
    })
}

/// What a node does; `None` for an id that is not a node.
pub(crate) type Effects<'e> = dyn Fn(&str) -> Option<Does> + 'e;

/// What a step does; `None` when its node is not known.
type StepDoes<'e> = dyn Fn(&Step) -> Option<Does> + 'e;

/// One plan per loaded workflow, keyed by its id.
pub(crate) fn seal_plans(
    loaded: &BTreeMap<String, LoadedWorkflow>,
    effects: &Effects<'_>,
) -> BTreeMap<String, Arc<RunPlan>> {
    loaded
        .keys()
        .map(|id| (id.clone(), Arc::new(RunPlan::seal(id, loaded, effects))))
        .collect()
}

/// The ids of `workflows` whose every run is journaled, whoever starts it: what they change is
/// more than one commit on the project database (ADR 0059). `native` are the engine's own nodes.
#[must_use]
pub fn journaled(
    workflows: &[(String, Workflow)],
    contracts: &BTreeMap<String, NodeContract>,
    native: &BTreeSet<String>,
) -> BTreeSet<String> {
    let load = |(id, workflow): &(String, Workflow)| {
        let loaded = LoadedWorkflow {
            id: id.clone(),
            workflow: workflow.clone(),
            request_shape: None,
        };
        (id.clone(), loaded)
    };
    let does = |id: &str| {
        let contract = contracts.get(id)?;
        Some(Does::of(contract, native.contains(id)))
    };
    let plans = seal_plans(&workflows.iter().map(load).collect(), &does);
    let kept = plans.into_iter().filter(|(_, p)| p.keeps == Keeps::Journal);
    kept.map(|(id, _)| id).collect()
}

/// What keeps a workflow with `continuous` (ADR 0083) from being one: its runs would be journaled,
/// or something stored starts or answers them.
#[must_use]
pub fn continuous_problems(
    workflows: &[(String, Workflow)],
    contracts: &BTreeMap<String, NodeContract>,
    native: &BTreeSet<String>,
) -> Vec<Problem> {
    if !workflows.iter().any(|(_, wf)| wf.continuous) {
        return Vec::new();
    }
    let journaled = journaled(workflows, contracts, native);
    let mut found = Vec::new();
    for (id, wf) in workflows.iter().filter(|(_, wf)| wf.continuous) {
        let mut tell = |field: &str, step: Option<String>, why: String| {
            let line = format!("{id}: the workflow is \"continuous\", and {why}");
            let hint = "Take \"continuous\" out, or make each pass one commit.";
            let mut problem = Problem::new("not-continuous", hint, line);
            problem.workflow = Some(id.clone());
            problem.field = Some(field.to_owned());
            problem.step = step;
            found.push(problem);
        };
        if let Some((field, what)) = stored_start(wf) {
            tell(
                field,
                None,
                format!("{what}, one for each pass. Take one of the two out."),
            );
        }
        if journaled.contains(id) {
            let (step, why) = why_journaled(&wf.steps, &|id| {
                let contract = contracts.get(id)?;
                Some((contract, Does::of(contract, native.contains(id))))
            });
            tell(
                "steps",
                step,
                format!("{why}, so BLOK would journal every pass."),
            );
        }
    }
    found
}

/// What in the trigger stores something for each run.
fn stored_start(wf: &Workflow) -> Option<(&'static str, &'static str)> {
    let trigger = wf.trigger.as_ref()?;
    let http = trigger.http.as_ref();
    [
        (
            "trigger.queue",
            trigger.queue.is_some(),
            "a queue keeps its jobs",
        ),
        (
            "trigger.stream",
            trigger.stream.is_some(),
            "a stream keeps its records",
        ),
        (
            "trigger.runs",
            trigger.runs.is_some(),
            "a \"runs\" trigger stores the run it starts",
        ),
        (
            "trigger.release",
            trigger.release.is_some(),
            "a \"release\" trigger stores the run it starts",
        ),
        (
            "trigger.http.idempotency",
            http.is_some_and(|http| http.idempotency.is_some()),
            "\"idempotency\" keeps each request's answer",
        ),
        (
            "trigger.mcp.idempotent",
            trigger.mcp.as_ref().is_some_and(|mcp| mcp.idempotent),
            "\"idempotent\" keeps each call's answer",
        ),
    ]
    .into_iter()
    .find_map(|(field, is, what)| is.then_some((field, what)))
}

/// The first thing in `entries` that makes a run need the journal, and its step.
fn why_journaled<'c>(
    entries: &[Entry],
    node: &dyn Fn(&str) -> Option<(&'c NodeContract, Does)>,
) -> (Option<String>, String) {
    let mut found = None;
    each_entry(entries, &mut |entry| {
        if found.is_some() {
            return;
        }
        let why = match entry {
            Entry::Wait(_) => Some((None, "it has a wait".to_owned())),
            Entry::Step(step) => why_step(step, node).map(|why| (Some(step.name.clone()), why)),
            _ => None,
        };
        found = why;
    });
    found.unwrap_or_else(|| {
        let why = "it changes the database more than once, or does more after its change than compute (one step, or one \"transaction\" block as the last thing it does, is one commit)";
        (None, why.to_owned())
    })
}

fn why_step<'c>(
    step: &Step,
    node: &dyn Fn(&str) -> Option<(&'c NodeContract, Does)>,
) -> Option<String> {
    let name = &step.name;
    if step.undo.as_ref().is_some_and(|undo| !undo.is_empty()) {
        return Some(format!("step \"{name}\" has an \"undo\""));
    }
    if step.deadline.is_some() {
        return Some(format!("step \"{name}\" has a \"deadline\""));
    }
    let (contract, does) = node(&step.node)?;
    if reads_only(step) {
        return None;
    }
    let effects = contract.effects.join(", ");
    (does == Does::Acts).then(|| {
        format!(
            "step \"{name}\" runs {}, which declares the effect {effects} (one that only looks, and changes nothing, declares an effect that ends in .read: http.read, network.read, local.read)",
            step.node
        )
    })
}

fn each_entry(entries: &[Entry], see: &mut dyn FnMut(&Entry)) {
    for entry in entries {
        see(entry);
        match entry {
            Entry::Step(step) => {
                for list in [&step.on_error, &step.undo].into_iter().flatten() {
                    each_entry(list, see);
                }
            }
            Entry::Parallel { parallel } => each_entry(parallel, see),
            Entry::Transaction(block) => each_entry(&block.steps, see),
            Entry::Conditions { conditions } => {
                for Branch::If { steps, .. } | Branch::Else { steps } in conditions {
                    each_entry(steps, see);
                }
            }
            Entry::Wait(_) | Entry::Fail(_) => {}
        }
    }
}

/// The ids of `workflows` the `roots` reach: themselves and every workflow their steps call,
/// directly or through others (what their plans hold).
pub(crate) fn reached(
    roots: &BTreeSet<String>,
    workflows: &[(String, Workflow)],
) -> BTreeSet<String> {
    let by_id: BTreeMap<&str, &Workflow> =
        workflows.iter().map(|(id, wf)| (id.as_str(), wf)).collect();
    let mut found = BTreeSet::new();
    let mut todo: Vec<&str> = roots.iter().map(String::as_str).collect();
    while let Some(id) = todo.pop() {
        let Some(wf) = by_id.get(id) else { continue };
        if found.insert(id.to_owned()) {
            step_nodes(&wf.steps, &mut todo);
        }
    }
    found
}

/// Whether the entries can do something that must not be lost or repeated: a wait, an undo, or
/// a step whose node changes state or is unknown. A sub-workflow's own entries are checked
/// as a workflow of the plan.
fn needs_journal(
    entries: &[Entry],
    workflows: &BTreeMap<String, LoadedWorkflow>,
    effects: &StepDoes<'_>,
) -> bool {
    entries.iter().any(|entry| match entry {
        Entry::Step(step) => {
            step.undo.as_ref().is_some_and(|undo| !undo.is_empty())
                || (!workflows.contains_key(&step.node)
                    && effects(step).is_none_or(Does::changes_state))
                || needs_journal(
                    step.on_error.as_deref().unwrap_or_default(),
                    workflows,
                    effects,
                )
        }
        Entry::Conditions { conditions } => conditions.iter().any(|branch| {
            let (Branch::If { steps, .. } | Branch::Else { steps }) = branch;
            needs_journal(steps, workflows, effects)
        }),
        Entry::Parallel { parallel } => needs_journal(parallel, workflows, effects),
        Entry::Transaction(tx) => needs_journal(&tx.steps, workflows, effects),
        Entry::Wait(_) => true,
        Entry::Fail(_) => false,
    })
}

/// Whether running the entries changes state at most once, in one commit on the project database,
/// with only computing after it. `wrote` says whether the commit was behind already, and then
/// whether it is behind the entries too. Anything this does not know well answers no: the run is
/// journaled, as it always could be.
fn commits_once(entries: &[Entry], effects: &StepDoes<'_>, wrote: &mut bool) -> bool {
    entries.iter().all(|entry| match entry {
        Entry::Step(step) => {
            let does = effects(step).unwrap_or(Does::Acts);
            if !plain(step, effects) {
                return false;
            }
            match does {
                Does::Computes => true,
                Does::Reads | Does::Asks => !*wrote,
                Does::WritesDb => !std::mem::replace(wrote, true) && step.each.is_none(),
                Does::Acts => false,
            }
        }
        Entry::Conditions { conditions } => {
            let before = *wrote;
            conditions.iter().all(|branch| {
                let (Branch::If { steps, .. } | Branch::Else { steps }) = branch;
                let mut inside = before;
                let once = commits_once(steps, effects, &mut inside);
                *wrote |= inside;
                once
            })
        }
        // A write beside other branches may commit while one of them fails.
        Entry::Parallel { parallel } => {
            let before = *wrote;
            commits_once(parallel, effects, wrote) && *wrote == before
        }
        Entry::Transaction(tx) => {
            !std::mem::replace(wrote, true) && only_database(&tx.steps, effects)
        }
        Entry::Wait(_) => false,
        Entry::Fail(_) => true,
    })
}

/// Whether the workflow `id` changes nothing and has nothing the journal keeps for it, over the
/// workflows it calls, `depth` of them deep.
fn only_reads(
    id: &str,
    workflows: &BTreeMap<String, LoadedWorkflow>,
    effects: &StepDoes<'_>,
    depth: u32,
) -> bool {
    let does = |step: &Step| match workflows.get(&step.node) {
        Some(_) => (depth > 0 && only_reads(&step.node, workflows, effects, depth - 1))
            .then_some(Does::Reads),
        None => effects(step),
    };
    workflows
        .get(id)
        .is_some_and(|wf| commits_nothing(&wf.workflow.steps, &does))
}

/// Whether running the entries changes no state at all.
fn commits_nothing(entries: &[Entry], effects: &StepDoes<'_>) -> bool {
    let mut wrote = false;
    commits_once(entries, effects, &mut wrote) && !wrote
}

/// Whether every step of a `transaction` block commits or rolls back with it.
fn only_database(entries: &[Entry], effects: &StepDoes<'_>) -> bool {
    entries.iter().all(|entry| match entry {
        Entry::Step(step) => {
            plain(step, effects)
                && effects(step).is_some_and(|does| !matches!(does, Does::Asks | Does::Acts))
        }
        Entry::Conditions { conditions } => conditions.iter().all(|branch| {
            let (Branch::If { steps, .. } | Branch::Else { steps }) = branch;
            only_database(steps, effects)
        }),
        Entry::Parallel { parallel } => only_database(parallel, effects),
        Entry::Transaction(tx) => only_database(&tx.steps, effects),
        Entry::Wait(_) => false,
        Entry::Fail(_) => true,
    })
}

/// A step with nothing the journal keeps for it: no undo, no deadline, no `onError` that changes
/// state.
fn plain(step: &Step, effects: &StepDoes<'_>) -> bool {
    step.undo.as_ref().is_none_or(Vec::is_empty)
        && step.deadline.is_none()
        && step.catch.is_none()
        && !needs_journal(
            step.on_error.as_deref().unwrap_or_default(),
            &BTreeMap::new(),
            effects,
        )
}

/// The most attempts a step's own `retries` allows among the entries; 0 when none sets it.
fn step_attempts(entries: &[Entry]) -> u32 {
    let most = |entry: &Entry| match entry {
        Entry::Step(step) => {
            let own = step.retries.map_or(0, |n| n.saturating_add(1));
            own.max(step.on_error.as_deref().map_or(0, step_attempts))
        }
        Entry::Conditions { conditions } => conditions
            .iter()
            .map(|branch| {
                let (Branch::If { steps, .. } | Branch::Else { steps }) = branch;
                step_attempts(steps)
            })
            .max()
            .unwrap_or(0),
        Entry::Parallel { parallel } => step_attempts(parallel),
        Entry::Transaction(tx) => step_attempts(&tx.steps),
        Entry::Fail(_) | Entry::Wait(_) => 0,
    };
    entries.iter().map(most).max().unwrap_or(0)
}

/// Every node id the entries call, nested ones included.
fn step_nodes<'a>(entries: &'a [Entry], out: &mut Vec<&'a str>) {
    for entry in entries {
        match entry {
            Entry::Step(step) => {
                out.push(&step.node);
                step_nodes(step.on_error.as_deref().unwrap_or_default(), out);
                step_nodes(step.undo.as_deref().unwrap_or_default(), out);
            }
            Entry::Conditions { conditions } => {
                for branch in conditions {
                    let (Branch::If { steps, .. } | Branch::Else { steps }) = branch;
                    step_nodes(steps, out);
                }
            }
            Entry::Parallel { parallel } => step_nodes(parallel, out),
            Entry::Transaction(tx) => step_nodes(&tx.steps, out),
            Entry::Fail(_) | Entry::Wait(_) => {}
        }
    }
}

/// The workflows that surely leave nothing behind and tell nobody anything: each of their steps is
/// off, or a built-in node that only computes or reads, or another workflow of these. A node of the
/// project is never taken for idle, since it may do more than its contract says.
#[must_use]
pub fn idle_workflows(
    workflows: &[(String, Workflow)],
    contracts: &BTreeMap<String, NodeContract>,
    native: &BTreeSet<String>,
) -> BTreeSet<String> {
    let calm = |id: &str| {
        native.contains(id)
            && contracts.get(id).is_some_and(|contract| {
                let mut effects = contract.effects.iter();
                effects.all(|effect| effect.rsplit('.').next() == Some("read"))
            })
    };
    let mut idle: BTreeSet<String> = workflows.iter().map(|(id, _)| id.clone()).collect();
    loop {
        let acting = workflows.iter().filter(|(id, _)| idle.contains(id));
        let acting: Vec<&String> = acting
            .filter(|(_, wf)| {
                let mut acts = false;
                crate::queries::visit(&wf.steps, &mut |step| {
                    acts |= !(step.off || calm(&step.node) || idle.contains(&step.node));
                });
                acts
            })
            .map(|(id, _)| id)
            .collect();
        if acting.is_empty() {
            return idle;
        }
        for id in acting {
            idle.remove(id);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn loaded(id: &str, steps: &serde_json::Value) -> (String, LoadedWorkflow) {
        let workflow = serde_json::from_value(serde_json::json!({ "name": id, "steps": steps }))
            .expect("workflow");
        (
            id.to_owned(),
            LoadedWorkflow {
                id: id.to_owned(),
                workflow,
                request_shape: None,
            },
        )
    }

    #[test]
    fn a_plan_holds_the_sub_workflows_it_reaches_and_changes_when_they_change() {
        let child = loaded(
            "child@1",
            &serde_json::json!([{ "name": "a", "node": "n/a@1" }]),
        );
        let parent = loaded(
            "parent@1",
            &serde_json::json!([{ "parallel": [{ "name": "c", "node": "child@1" }] }]),
        );
        let other = loaded("other@1", &serde_json::json!([]));
        let mut all: BTreeMap<_, _> = [child, parent, other].into_iter().collect();
        let effects = |id: &str| {
            Some(if id == "n/b@1" {
                Does::Acts
            } else {
                Does::Reads
            })
        };
        let plans = seal_plans(&all, &effects);
        let plan = &plans["parent@1"];
        assert!(plan.workflow("child@1").is_some());
        assert!(plan.workflow("other@1").is_none());
        assert_eq!(plan.hash().len(), 64);

        let again = RunPlan::from_stored(plan.hash(), plan.json()).unwrap();
        assert_eq!(again.workflow("child@1").unwrap().id, "child@1");

        all.insert(
            "child@1".to_owned(),
            loaded(
                "child@1",
                &serde_json::json!([{ "name": "b", "node": "n/b@1" }]),
            )
            .1,
        );
        assert!(!plan.durable(), "n/a@1 has no effects");
        assert!(
            again.durable(),
            "a stored plan is resumed, so it is durable"
        );
        assert_ne!(seal_plans(&all, &effects)["parent@1"].hash(), plan.hash());
        assert!(
            seal_plans(&all, &effects)["parent@1"].durable(),
            "n/b@1, two workflows down, has effects"
        );
        assert_eq!(
            seal_plans(&all, &effects)["other@1"].hash(),
            plans["other@1"].hash()
        );
    }

    #[test]
    fn a_wait_an_undo_or_an_unknown_node_needs_the_journal() {
        let none = |_: &str| Some(Does::Reads);
        for steps in [
            serde_json::json!([{ "wait": { "event": "paid" } }]),
            serde_json::json!([{ "name": "a", "node": "n/a@1", "undo": [{ "name": "u", "node": "n/u@1" }] }]),
            serde_json::json!([{ "conditions": [{ "else": [{ "name": "a", "node": "n/a@1" }] }] }]),
        ] {
            let all: BTreeMap<_, _> = [loaded("w@1", &steps)].into_iter().collect();
            let unknown = |id: &str| (id != "n/a@1").then_some(Does::Reads);
            let durable = seal_plans(&all, &none)["w@1"].durable()
                || seal_plans(&all, &unknown)["w@1"].durable();
            assert!(durable, "{steps}");
        }
    }

    fn assert_keeps(keeps: Keeps, workflows: &[serde_json::Value]) {
        let effects = |id: &str| {
            Some(match id {
                "pure" => Does::Computes,
                "read" => Does::Reads,
                "db" => Does::WritesDb,
                "act" => Does::Acts,
                _ => return None,
            })
        };
        for steps in workflows {
            let all: BTreeMap<_, _> = [loaded("w@1", steps)].into_iter().collect();
            assert_eq!(seal_plans(&all, &effects)["w@1"].keeps, keeps, "{steps}");
        }
    }

    /// Which workflows run without the journal when their caller waits (ADR 0059).
    #[test]
    fn only_a_single_commit_with_nothing_that_can_fail_after_it_skips_the_journal() {
        use serde_json::{Value, json};
        let step = |node: &str| json!({ "name": node, "node": node });
        let with = |key: &str, value: Value| {
            let mut step = step("db");
            step[key] = value;
            step
        };
        let block = |steps: Value| json!({ "transaction": "t", "steps": steps });
        let either = |yes: Value, no: Value| json!({ "conditions": [{ "if": "1 == 1", "steps": yes }, { "else": no }] });
        let refuse = json!({ "if": "1 == 1", "fail": "no" });
        let (pure, read, db, act) = (step("pure"), step("read"), step("db"), step("act"));
        assert_keeps(Keeps::Nothing, &[json!([read, pure])]);
        assert_keeps(
            Keeps::OneCommit,
            &[
                json!([db]),
                json!([read, refuse, db, pure, refuse]),
                json!([read, block(json!([db, read, db]))]),
                json!([either(json!([db]), json!([db]))]),
            ],
        );
        assert_keeps(
            Keeps::Journal,
            &[
                json!([db, db]),
                json!([db, read]),
                json!([db, block(json!([db]))]),
                json!([either(json!([db]), json!([])), db]),
                json!([act]),
                json!([step("unknown")]),
                json!([block(json!([act]))]),
                json!([{ "parallel": [db, read] }]),
                json!([with("each", json!("${request.body.items}"))]),
                json!([with("undo", json!([db]))]),
                json!([with("onError", json!([db]))]),
                json!([with("deadline", json!("1m"))]),
                json!([db, { "wait": { "event": "paid" } }]),
            ],
        );
    }

    /// BLOK-383: a called workflow that only reads leaves its caller's one commit alone.
    #[test]
    fn a_called_workflow_that_only_reads_does_not_ask_for_the_journal() {
        use serde_json::json;
        let step = |node: &str| json!({ "name": "s", "node": node });
        let effects = |id: &str| match id {
            "pure" => Some(Does::Computes),
            "read" => Some(Does::Reads),
            "db" => Some(Does::WritesDb),
            _ => None,
        };
        let all: BTreeMap<_, _> = vec![
            loaded("collect@1", &json!([step("read"), step("pure")])),
            loaded("deep@1", &json!([step("collect@1")])),
            loaded("save@1", &json!([step("db")])),
            loaded("sleep@1", &json!([{ "wait": { "for": "1s" } }])),
            loaded("loop@1", &json!([step("loop@1")])),
            loaded("a@1", &json!([step("deep@1"), step("db"), step("pure")])),
            loaded("after@1", &json!([step("db"), step("collect@1")])),
            loaded("saves@1", &json!([step("save@1")])),
            loaded("sleeps@1", &json!([step("sleep@1"), step("db")])),
            loaded("loops@1", &json!([step("loop@1"), step("db")])),
        ]
        .into_iter()
        .collect();
        let plans = seal_plans(&all, &effects);
        assert_eq!(plans["deep@1"].keeps, Keeps::Nothing);
        assert_eq!(plans["a@1"].keeps, Keeps::OneCommit);
        for id in ["after@1", "saves@1", "sleeps@1", "loops@1"] {
            assert_eq!(plans[id].keeps, Keeps::Journal, "{id}");
        }
    }

    /// BLOK-393: an outside read before the one commit, even one an `if` nearly always skips.
    #[test]
    fn an_outside_read_before_the_commit_does_not_ask_for_the_journal() {
        use serde_json::json;
        let step = |node: &str| json!({ "name": "s", "node": node });
        let effects = |id: &str| match id {
            "asks" => Some(Does::Asks),
            "db" => Some(Does::WritesDb),
            "act" => Some(Does::Acts),
            _ => None,
        };
        let either = json!({ "conditions": [{ "if": "${request.body.url} != null", "steps": [step("asks")] }, { "else": [] }] });
        let all: BTreeMap<_, _> = vec![
            loaded("before@1", &json!([step("asks"), step("db")])),
            loaded(
                "maybe@1",
                &json!([either, { "transaction": "keep", "steps": [step("db")] }]),
            ),
            loaded("asks@1", &json!([step("asks")])),
            loaded("calls@1", &json!([step("asks@1"), step("db")])),
            loaded("after@1", &json!([step("db"), step("asks")])),
            loaded(
                "inside@1",
                &json!([{ "transaction": "keep", "steps": [step("asks"), step("db")] }]),
            ),
            loaded("acts@1", &json!([step("asks"), step("act"), step("db")])),
            loaded(
                "waits@1",
                &json!([step("asks"), { "wait": { "for": "1s" } }, step("db")]),
            ),
        ]
        .into_iter()
        .collect();
        let plans = seal_plans(&all, &effects);
        for id in ["before@1", "maybe@1", "asks@1", "calls@1"] {
            assert_eq!(plans[id].keeps, Keeps::OneCommit, "{id}");
        }
        for id in ["after@1", "inside@1", "acts@1", "waits@1"] {
            assert_eq!(plans[id].keeps, Keeps::Journal, "{id}");
        }
    }

    #[test]
    fn a_node_that_only_asks_outside_is_told_from_one_that_acts() {
        let does = |effects: &[&str]| {
            let mut contract = NodeContract::new("n@1", JsonSchema::any(), JsonSchema::any());
            contract.effects = effects.iter().map(|e| (*e).to_owned()).collect();
            Does::of(&contract, false)
        };
        assert_eq!(does(&["http.read"]), Does::Asks);
        assert_eq!(does(&["network.read", "db.read"]), Does::Asks);
        for effects in [
            &["http.read", "http"],
            &["http.read", "db"],
            &["http.read", "db.touch"],
        ] {
            assert_eq!(does(effects), Does::Acts, "{effects:?}");
        }
    }

    #[test]
    fn a_project_node_with_a_connection_may_reach_further_than_the_database() {
        let mut contract = NodeContract::new("n@1", JsonSchema::any(), JsonSchema::any());
        contract.effects = vec!["db".to_owned()];
        assert_eq!(Does::of(&contract, false), Does::WritesDb);
        contract.connections = crate::nodes::query::other_database();
        assert_eq!(Does::of(&contract, false), Does::Acts);
        assert_eq!(Does::of(&contract, true), Does::WritesDb);
        contract.effects.push("http".to_owned());
        assert_eq!(Does::of(&contract, true), Does::Acts);
        contract.effects.clear();
        assert_eq!(
            Does::of(&contract, false),
            Does::Reads,
            "a worker can be lost"
        );
        assert_eq!(Does::of(&contract, true), Does::Computes);
    }
}
