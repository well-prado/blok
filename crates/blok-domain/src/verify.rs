//! Workflow verification (ADR 0041): checks that follow every path of a workflow's IR, run by
//! `blokctl check` as warnings (errors under blok.json `"verify": "strict"`).
//!
//! The IR is finite and data-only, so these checks are exact over it and cost a node's author
//! nothing, whatever language the nodes are written in. Paths are followed by a forward walk:
//! each `if`/`else` branch is walked on its own and the states are joined where the branches
//! meet, so a finding names the branch it came from without enumerating every combination.
//!
//! Rules (each finding carries its rule id, which blok.json `"verifyAllow"` can accept per
//! workflow):
//! - `no-undo`: a step with an outside effect (anything but `db` or a `*.read` effect, and not an
//!   `http/request@1` GET) runs, a later step on the same path can fail with a declared error
//!   that is not retryable (or a `fail` entry fails, or a `wait` times out), neither handles it
//!   with `onError`, and the effect step has no `undo`: a failed run leaves the effect behind.
//!   A `fail` whose `if` reads the effect step's own output is its reaction to that step, and
//!   is not counted.
//! - `money-guard`: a workflow that moves money (a node with effect `payment` or `money`, here
//!   or in a workflow it calls) is served by an `http` trigger without `idempotency.required`
//!   and `rateLimit`, or by an `mcp` trigger that is not `idempotent` (ADR 0028); or such a
//!   route, or one that requires an `Idempotency-Key`, has a number in its body that an empty
//!   form input leaves out or makes null, while it takes forms.
//! - `wait-forever`: a `wait` for an event without `timeout`, in a workflow whose own `timeout`
//!   does not count its waits: that path may never end.
//! - `blocked-stream`: a `stream` trigger without `maxAttempts`: a record that always fails holds
//!   every record after it in its partition, for good.
//! - `unreachable`: entries after a `fail` with no `if` never run.
//! - `kept-writes`: a step inside a `transaction` block whose node keeps its writes on an error
//!   (contract `keepsWrites`): the error rolls the whole block back,
//!   and the write that had to stay (a counted login try) with it.
//! - `stored-copy`: content of `neverStore` (ADR 0083) goes where BLOK stores it: through a step
//!   without it, a queue, a stream or a child run, or the stored request.
//! - `not-resumed`: a workflow with `neverStore` leaves more than one thing behind, one after the
//!   other, and a crash between them leaves it half done.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::contract::{NodeContract, step_raises};
use crate::ir::{Branch, Entry, HttpTrigger, OnTimeout, Step, WaitEntry, Workflow};
use crate::never_store::{self, RULE_NOT_RESUMED, RULE_STORED_COPY};
use crate::problem::Problem;
use crate::schema::{JsonSchema, SchemaType};

pub const RULE_NO_UNDO: &str = "no-undo";
pub const RULE_MONEY_GUARD: &str = "money-guard";
pub const RULE_WAIT_FOREVER: &str = "wait-forever";
pub const RULE_BLOCKED_STREAM: &str = "blocked-stream";
pub const RULE_UNREACHABLE: &str = "unreachable";
pub const RULE_KEPT_WRITES: &str = "kept-writes";

/// Effects a database transaction or a re-read leaves nothing behind for; any `<kind>.read`
/// (`http.read`, `network.read`) is a read too.
const LOCAL_EFFECTS: &[&str] = &["db", "db.read", "db.touch", "read"];

fn is_outside(effect: &str) -> bool {
    !LOCAL_EFFECTS.contains(&effect)
        && effect
            .rsplit_once('.')
            .is_none_or(|(_, kind)| kind != "read")
}

/// What a step does that a rollback of the database cannot take back, by the effects its node
/// declares; nothing for a `GET` or `HEAD` of `http/request@1`.
#[must_use]
pub fn outside_effects(step: &Step, contract: &NodeContract) -> Vec<String> {
    let effects = contract.effects.iter().filter(|e| is_outside(e));
    effects.filter(|_| !reads_only(step)).cloned().collect()
}

/// The built-in HTTP node: a `GET` or `HEAD` it sends changes nothing.
const HTTP_NODE: &str = "http/request@1";
/// Effects that move money.
const MONEY_EFFECTS: &[&str] = &["payment", "money"];

/// One finding of the verifier.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Finding {
    pub workflow: String,
    pub rule: &'static str,
    /// The path in the workflow's own words: the branches taken and the steps involved.
    pub path: String,
    pub message: String,
    /// The step or wait to change; `None` when it is the trigger or a `fail`.
    pub step: Option<String>,
}

impl Finding {
    /// This finding as `blokctl check --json` gives it, a warning.
    pub fn problem(&self, workflows: &[(String, Workflow)]) -> Problem {
        let hint = match self.rule {
            RULE_NO_UNDO => "Give the step an \"undo\", or move it after the steps that can fail.",
            RULE_MONEY_GUARD => {
                "Set \"idempotency\": { \"required\": true }, \"rateLimit\" and \"accept\": \"application/json\" on the trigger."
            }
            RULE_WAIT_FOREVER => "Give the wait a \"timeout\".",
            RULE_BLOCKED_STREAM => "Set \"maxAttempts\" on the stream trigger.",
            RULE_KEPT_WRITES => "Move the step out of the \"transaction\" block.",
            RULE_STORED_COPY => "Give the step \"neverStore\" too, or pass a reference.",
            RULE_NOT_RESUMED => "Make its changes one \"transaction\" block.",
            _ => "Take it out, or give the \"fail\" before it an \"if\".",
        };
        let mut problem = Problem::new(self.rule, hint, self.to_string()).warning();
        problem.message = format!("{}: {}", self.path, self.message);
        let own = workflows.iter().find(|(id, _)| *id == self.workflow);
        if let Some((id, workflow)) = own {
            problem = problem
                .in_workflow(id)
                .in_step(self.step.as_deref(), workflow);
        }
        if self.path.starts_with("trigger") {
            let field = self.path.split(' ').take(2).collect::<Vec<_>>().join(".");
            problem.field = Some(field);
        }
        problem
    }
}

/// Whether the wait can end its run: an event that does not come before the timeout.
fn fails_late(wait: &WaitEntry) -> bool {
    let spec = &wait.wait;
    spec.event.is_some() && spec.timeout.is_some() && spec.on_timeout == OnTimeout::Fail
}

impl std::fmt::Display for Finding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} [{}] {}: {}",
            self.workflow, self.rule, self.path, self.message
        )
    }
}

/// What a step's unit can do, as far as the verifier cares.
#[derive(Debug, Clone, Default)]
struct UnitInfo {
    /// Effects that outlive a failed run.
    outside: Vec<String>,
    /// Declared error codes it can fail with.
    errors: Vec<String>,
    moves_money: bool,
}

/// Verifies every workflow; findings are sorted by workflow, then rule.
pub fn verify_workflows(
    workflows: &[(String, Workflow)],
    contracts: &BTreeMap<String, NodeContract>,
) -> Vec<Finding> {
    let contract = |id: &str| contracts.get(id);
    let units = Units::new(workflows, &contract);
    let effects = |id: &str| contracts.get(id).map(|c| c.effects.clone());
    let each = workflows.iter();
    let mut findings: Vec<Finding> = each
        .flat_map(|(id, workflow)| {
            let mut found = verify_one(id, workflow, &units);
            found.extend(never_store::findings(id, workflow, workflows, &effects));
            found
        })
        .collect();
    findings.sort();
    findings.dedup();
    findings
}

/// The workflow's own `timeout` counts its waits, so none of them lasts for good.
fn ends_by_itself(workflow: &Workflow) -> bool {
    let limits = workflow.timeout.as_ref().map(crate::RunTimeout::limits);
    limits.is_some_and(|limits| limits.is_ok_and(|limits| limits.total.is_some()))
}

/// What [`verify_workflows`] finds in the workflow `id` alone, on the contracts of `contract`.
pub fn verify_workflow<'a>(
    id: &str,
    workflows: &'a [(String, Workflow)],
    contract: &'a dyn Fn(&str) -> Option<&'a NodeContract>,
) -> Vec<Finding> {
    let units = Units::new(workflows, contract);
    let own = workflows.iter().find(|(known, _)| known == id);
    let effects = |id: &str| contract(id).map(|c| c.effects.clone());
    let mut findings = own.map_or_else(Vec::new, |(id, wf)| {
        let mut found = verify_one(id, wf, &units);
        found.extend(never_store::findings(id, wf, workflows, &effects));
        found
    });
    findings.sort();
    findings.dedup();
    findings
}

fn verify_one(id: &str, workflow: &Workflow, units: &Units<'_>) -> Vec<Finding> {
    let mut walker = Walker {
        workflow: id,
        units,
        ends: ends_by_itself(workflow),
        findings: Vec::new(),
        seen: BTreeSet::new(),
        later: BTreeMap::new(),
    };
    walker.walk(&workflow.steps, &Trail::default(), Vec::new());
    let mut findings = walker.finish();
    findings.extend(money_guard(id, workflow, units));
    findings.extend(empty_amount(id, workflow, units));
    findings.extend(blocked_stream(id, workflow));
    findings
}

/// A stream consumer that never gives up on a record (BLOK-251).
fn blocked_stream(id: &str, workflow: &Workflow) -> Option<Finding> {
    let stream = workflow.trigger.as_ref()?.stream.as_ref()?;
    stream.max_attempts.is_none().then(|| Finding {
        workflow: id.to_owned(),
        rule: RULE_BLOCKED_STREAM,
        path: format!("trigger stream \"{}\"", stream.name),
        message: format!(
            "has no \"maxAttempts\", so a record that always fails is retried without end and holds every record after it in its partition; with \"maxAttempts\": 10 it moves to the stream \"{}\" and the group goes on",
            stream.dead_stream()
        ),
        step: None,
    })
}

/// Unit info for nodes (from contracts) and workflows used as steps (from their own steps).
struct Units<'a> {
    contract: &'a dyn Fn(&str) -> Option<&'a NodeContract>,
    workflows: BTreeMap<&'a str, &'a Workflow>,
    memo: std::cell::RefCell<BTreeMap<String, UnitInfo>>,
}

impl<'a> Units<'a> {
    fn new(
        workflows: &'a [(String, Workflow)],
        contract: &'a dyn Fn(&str) -> Option<&'a NodeContract>,
    ) -> Self {
        Self {
            contract,
            workflows: workflows.iter().map(|(id, w)| (id.as_str(), w)).collect(),
            memo: std::cell::RefCell::new(BTreeMap::new()),
        }
    }

    fn info(&self, id: &str) -> UnitInfo {
        if let Some(contract) = (self.contract)(id) {
            return contract_info(contract);
        }
        if let Some(known) = self.memo.borrow().get(id) {
            return known.clone();
        }
        let Some(workflow) = self.workflows.get(id) else {
            return UnitInfo::default();
        };
        // Seed the memo first, so a circle of workflows ends (`check` reports the circle).
        self.memo
            .borrow_mut()
            .insert(id.to_owned(), UnitInfo::default());
        let mut info = UnitInfo::default();
        self.collect(&workflow.steps, &mut info);
        info.outside.sort();
        info.outside.dedup();
        info.errors.sort();
        info.errors.dedup();
        self.memo.borrow_mut().insert(id.to_owned(), info.clone());
        info
    }

    /// The errors a step can fail with: its unit's, less the ones its inputs do not raise and
    /// the ones it catches, as the checker counts them.
    fn step_errors(&self, step: &Step, info: &UnitInfo) -> Vec<String> {
        let contract = (self.contract)(&step.node);
        let raises = |code: &str| {
            contract
                .is_none_or(|c| step_raises(code, &c.error_inputs, Some(&c.input), &step.inputs))
        };
        info.errors
            .iter()
            .filter(|code| raises(code))
            .filter(|code| !step.catch.as_ref().is_some_and(|catch| catch.takes(code)))
            .cloned()
            .collect()
    }

    fn collect(&self, entries: &[Entry], into: &mut UnitInfo) {
        for entry in entries {
            match entry {
                Entry::Step(step) if step.off => {}
                Entry::Step(step) => {
                    let inner = self.info(&step.node);
                    into.moves_money |= inner.moves_money;
                    if step.on_error.is_none() {
                        into.errors.extend(self.step_errors(step, &inner));
                    }
                    if step.undo.is_none() {
                        into.outside.extend(inner.outside);
                    }
                }
                Entry::Fail(fail) => into.errors.push(fail.fail.clone()),
                Entry::Wait(wait) if fails_late(wait) => {
                    into.errors.push("wait_timeout".to_owned());
                }
                Entry::Wait(_) => {}
                Entry::Transaction(tx) => self.collect(&tx.steps, into),
                Entry::Parallel { parallel } => self.collect(parallel, into),
                Entry::Conditions { conditions } => {
                    for branch in conditions {
                        let (Branch::If { steps, .. } | Branch::Else { steps }) = branch;
                        self.collect(steps, into);
                    }
                }
            }
        }
    }
}

fn contract_info(contract: &NodeContract) -> UnitInfo {
    UnitInfo {
        outside: contract
            .effects
            .iter()
            .filter(|e| is_outside(e))
            .cloned()
            .collect(),
        // A retryable code retries the durable run (ADR 0022), so the run does not end on it.
        errors: contract
            .all_error_codes()
            .into_iter()
            .filter(|code| !contract.retryable.contains(code))
            .collect(),
        moves_money: contract
            .effects
            .iter()
            .any(|e| MONEY_EFFECTS.contains(&e.as_str())),
    }
}

/// The branches taken to reach a point, in the workflow's words.
#[derive(Debug, Clone, Default)]
struct Trail(Vec<String>);

impl Trail {
    fn with(&self, part: String) -> Self {
        let mut parts = self.0.clone();
        parts.push(part);
        Self(parts)
    }

    /// The part of this trail after `prefix` (the branches shared with it dropped).
    fn after(&self, prefix: &Self) -> Self {
        let shared = self
            .0
            .iter()
            .zip(&prefix.0)
            .take_while(|(a, b)| a == b)
            .count();
        Self(self.0[shared..].to_vec())
    }

    fn show(&self, last: &str) -> String {
        let mut parts = self.0.clone();
        parts.push(last.to_owned());
        parts.join(" -> ")
    }
}

/// A step with an outside effect and no undo, still open on the current path.
#[derive(Debug, Clone)]
struct Pending {
    step: String,
    effects: Vec<String>,
    trail: Trail,
}

struct Walker<'a, 'u> {
    workflow: &'a str,
    /// The workflow's own `timeout` ends its waits.
    ends: bool,
    units: &'a Units<'u>,
    findings: Vec<Finding>,
    seen: BTreeSet<(String, String, String)>,
    /// Failure points counted after the first, by effect step.
    later: BTreeMap<String, usize>,
}

impl Walker<'_, '_> {
    /// Walks `entries` from `pending`; the pending effects where the list ends, or `None` when
    /// every path through it ends in a `fail`.
    fn walk(
        &mut self,
        entries: &[Entry],
        trail: &Trail,
        mut pending: Vec<Pending>,
    ) -> Option<Vec<Pending>> {
        for (index, entry) in entries.iter().enumerate() {
            let Some(after) = self.entry(entry, trail, pending) else {
                if let Some(next) = entries.get(index + 1) {
                    self.unreachable(trail, next);
                }
                return None;
            };
            pending = after;
        }
        Some(pending)
    }

    fn entry(
        &mut self,
        entry: &Entry,
        trail: &Trail,
        pending: Vec<Pending>,
    ) -> Option<Vec<Pending>> {
        match entry {
            Entry::Step(step) => Some(self.step(step, trail, pending)),
            Entry::Fail(fail) => {
                let at = format!("fail \"{}\"", fail.fail);
                let codes = std::slice::from_ref(&fail.fail);
                self.fails(&pending, trail, &at, codes, fail.condition.as_deref());
                fail.condition.as_ref().map(|_| pending)
            }
            Entry::Wait(wait) => {
                let name = wait.name.clone().unwrap_or_else(|| "wait".to_owned());
                if let Some(event) = &wait.wait.event {
                    if fails_late(wait) {
                        let at = format!("wait \"{name}\"");
                        self.fails(&pending, trail, &at, &["wait_timeout".to_owned()], None);
                    } else if wait.wait.timeout.is_none() && !self.ends {
                        self.push(
                            RULE_WAIT_FOREVER,
                            wait.name.as_ref(),
                            trail.show(&format!("wait \"{name}\"")),
                            format!(
                                "waits for event \"{event}\" with no \"timeout\", so this path may never end; give the wait or the workflow a timeout"
                            ),
                        );
                    }
                }
                Some(pending)
            }
            Entry::Transaction(tx) => {
                let inner = trail.with(format!("transaction \"{}\"", tx.transaction));
                self.kept_writes(&tx.steps, &inner);
                self.walk(&tx.steps, &inner, pending)
            }
            Entry::Parallel { parallel } => self.walk(parallel, trail, pending),
            Entry::Conditions { conditions } => self.branches(conditions, trail, pending),
        }
    }

    fn branches(
        &mut self,
        conditions: &[Branch],
        trail: &Trail,
        pending: Vec<Pending>,
    ) -> Option<Vec<Pending>> {
        let mut joined: Option<Vec<Pending>> = None;
        let mut has_else = false;
        for branch in conditions {
            let (label, steps) = match branch {
                Branch::If { condition, steps } => (format!("if {condition}"), steps),
                Branch::Else { steps } => {
                    has_else = true;
                    ("else".to_owned(), steps)
                }
            };
            if let Some(after) = self.walk(steps, &trail.with(label), pending.clone()) {
                joined = Some(join(joined.unwrap_or_default(), after));
            }
        }
        if !has_else {
            joined = Some(join(joined.unwrap_or_default(), pending));
        }
        joined
    }

    fn step(&mut self, step: &Step, trail: &Trail, pending: Vec<Pending>) -> Vec<Pending> {
        if step.off {
            return pending;
        }
        let mut info = self.units.info(&step.node);
        if reads_only(step) {
            info.outside.clear();
        }
        let at = format!("step \"{}\"", step.name);
        let skipped = step.condition.as_ref().map(|_| pending.clone());
        let mut after = pending;
        if let Some(handler) = &step.on_error {
            let inner = trail.with(format!("{at} fails, onError"));
            // The run ends with the step's error once they ran: the steps after this one follow
            // only its success.
            self.walk(handler, &inner, after.clone());
        } else {
            let codes = self.units.step_errors(step, &info);
            self.fails(&after, trail, &at, &codes, None);
        }
        if step.undo.is_none() && !info.outside.is_empty() {
            after.push(Pending {
                step: step.name.clone(),
                effects: info.outside,
                trail: trail.clone(),
            });
        }
        match skipped {
            Some(not_run) => join(after, not_run),
            None => after,
        }
    }

    /// A failure point: every open effect on the path gets a `no-undo` finding, the first
    /// failure point after it in full and the others counted. A `fail` whose `if` reads the
    /// effect step's own output reacts to that step's outcome, so it is not counted against it.
    fn fails(
        &mut self,
        pending: &[Pending],
        trail: &Trail,
        at: &str,
        codes: &[String],
        condition: Option<&str>,
    ) {
        let Some(code) = codes.first() else {
            return;
        };
        let more = if codes.len() > 1 {
            format!(" (or {} more)", codes.len() - 1)
        } else {
            String::new()
        };
        for open in pending {
            let reacts = condition.is_some_and(|c| c.contains(&format!("${{{}.", open.step)));
            if reacts
                || !self
                    .seen
                    .insert((open.step.clone(), at.to_owned(), String::new()))
            {
                continue;
            }
            if let Some(count) = self.later.get_mut(&open.step) {
                *count += 1;
                continue;
            }
            self.later.insert(open.step.clone(), 0);
            let path = format!(
                "{} -> {}",
                open.trail.show(&format!(
                    "step \"{}\" ({})",
                    open.step,
                    open.effects.join(", ")
                )),
                trail.after(&open.trail).show(at)
            );
            self.push(
                RULE_NO_UNDO,
                Some(&open.step),
                path,
                format!(
                    "{at} can fail with \"{code}\"{more} after step \"{}\" did {}, and \"{}\" has no undo: give it an \"undo\", handle the error with \"onError\", or move the effect after the steps that can fail",
                    open.step,
                    open.effects.join(", "),
                    open.step
                ),
            );
        }
    }

    /// Adds "(and N more failure points)" to each `no-undo` finding that had more.
    fn finish(mut self) -> Vec<Finding> {
        for finding in &mut self.findings {
            if finding.rule != RULE_NO_UNDO {
                continue;
            }
            let step = finding
                .message
                .split("after step \"")
                .nth(1)
                .and_then(|rest| rest.split('"').next())
                .unwrap_or_default()
                .to_owned();
            if let Some(count) = self.later.get(&step).filter(|n| **n > 0) {
                let _ = write!(
                    finding.message,
                    " ({count} more failure point(s) follow it)"
                );
            }
        }
        self.findings
    }

    /// Steps of a transaction block whose refusal would take back a write their node means to
    /// keep.
    fn kept_writes(&mut self, entries: &[Entry], trail: &Trail) {
        for entry in entries {
            match entry {
                Entry::Step(step) if !step.off => {
                    let contract = (self.units.contract)(&step.node);
                    if let Some(code) = contract.and_then(|c| c.keeps_writes.first()) {
                        self.push(
                            RULE_KEPT_WRITES,
                            Some(&step.name),
                            trail.show(&describe(entry)),
                            format!(
                                "\"{code}\" of {} keeps what the step wrote, but it fails the block, which rolls everything back: move the step out of the transaction",
                                step.node
                            ),
                        );
                    }
                }
                Entry::Parallel { parallel } => self.kept_writes(parallel, trail),
                Entry::Conditions { conditions } => {
                    for branch in conditions {
                        let (Branch::If { steps, .. } | Branch::Else { steps }) = branch;
                        self.kept_writes(steps, trail);
                    }
                }
                // A block inside a block is walked on its own.
                _ => {}
            }
        }
    }

    fn unreachable(&mut self, trail: &Trail, next: &Entry) {
        let name = match next {
            Entry::Step(step) => Some(&step.name),
            Entry::Wait(wait) => wait.name.as_ref(),
            _ => None,
        };
        self.push(
            RULE_UNREACHABLE,
            name,
            trail.show(&describe(next)),
            "a fail with no \"if\" comes before it, so it never runs".to_owned(),
        );
    }

    fn push(&mut self, rule: &'static str, step: Option<&String>, path: String, message: String) {
        self.findings.push(Finding {
            workflow: self.workflow.to_owned(),
            rule,
            path,
            message,
            step: step.cloned(),
        });
    }
}

/// An `http/request@1` step whose `method` is a literal `GET` or `HEAD` (or unset: `GET`).
#[must_use]
pub fn reads_only(step: &Step) -> bool {
    step.node == HTTP_NODE
        && step
            .inputs
            .iter()
            .find(|(key, _)| key.as_str() == "method")
            .map(|(_, value)| value)
            .is_none_or(|m| {
                m.as_str().is_some_and(|m| {
                    m.eq_ignore_ascii_case("get") || m.eq_ignore_ascii_case("head")
                })
            })
}

fn describe(entry: &Entry) -> String {
    match entry {
        Entry::Step(step) => format!("step \"{}\"", step.name),
        Entry::Fail(fail) => format!("fail \"{}\"", fail.fail),
        Entry::Wait(wait) => format!("wait \"{}\"", wait.name.as_deref().unwrap_or("wait")),
        Entry::Transaction(tx) => format!("transaction \"{}\"", tx.transaction),
        Entry::Parallel { .. } => "parallel".to_owned(),
        Entry::Conditions { .. } => "conditions".to_owned(),
    }
}

/// Joins the open effects of two paths that meet.
fn join(mut a: Vec<Pending>, b: Vec<Pending>) -> Vec<Pending> {
    for open in b {
        if !a.iter().any(|known| known.step == open.step) {
            a.push(open);
        }
    }
    a
}

fn money_guard(id: &str, workflow: &Workflow, units: &Units<'_>) -> Vec<Finding> {
    let mut info = UnitInfo::default();
    units.collect(&workflow.steps, &mut info);
    let Some(trigger) = workflow.trigger.as_ref().filter(|_| info.moves_money) else {
        return Vec::new();
    };
    let mut missing = Vec::new();
    if let Some(http) = &trigger.http {
        if !http.idempotency.as_ref().is_some_and(|i| i.required) {
            missing.push("\"idempotency\": { \"required\": true }");
        }
        if http.rate_limit.is_none() && !http.named_limit {
            missing.push("\"rateLimit\"");
        }
    }
    if let Some(mcp) = &trigger.mcp {
        if !mcp.idempotent {
            missing.push("mcp \"idempotent\": true");
        }
        if mcp.rate_limit.is_none() {
            missing.push("mcp \"rateLimit\"");
        }
    }
    let finding = |path: &str, message: String| Finding {
        workflow: id.to_owned(),
        rule: RULE_MONEY_GUARD,
        path: path.to_owned(),
        message,
        step: None,
    };
    let mut out = Vec::new();
    if !missing.is_empty() {
        let message = format!(
            "this workflow moves money (a node with effect payment or money) but its trigger lacks {} (ADR 0028)",
            missing.join(" and ")
        );
        out.push(finding("trigger", message));
    }
    out
}

/// A money route where a form's empty input passes as a number that was not sent (BLOK-345). A
/// route that requires an `Idempotency-Key` is one too, whatever its nodes' effects: it may queue
/// the refund, or send it with a node that declares `http` (BLOK-347).
fn empty_amount(id: &str, workflow: &Workflow, units: &Units<'_>) -> Option<Finding> {
    let http = workflow.trigger.as_ref()?.http.as_ref()?;
    let keyed = http.idempotency.as_ref().is_some_and(|i| i.required);
    let mut info = UnitInfo::default();
    units.collect(&workflow.steps, &mut info);
    let numbers = numbers_a_form_may_drop(http);
    if numbers.is_empty() || !(keyed || info.moves_money) {
        return None;
    }
    let why = if info.moves_money {
        "this workflow moves money"
    } else {
        "this route requires an Idempotency-Key, as one that moves money does"
    };
    Some(Finding {
        workflow: id.to_owned(),
        rule: RULE_MONEY_GUARD,
        path: "trigger.http.body".to_owned(),
        message: format!(
            "{why}, and a form that sends {} empty runs as if it had not sent it: \
             \"this amount\" could become \"all of it\". Set \"accept\": \"application/json\" on the trigger, \
             or make it required and not null",
            numbers.join(" or ")
        ),
        step: None,
    })
}

/// The number fields of a route's body that an empty input of a form leaves without a value
/// (`coerce_form_fields`: left out, or null where the field takes null), when the route takes
/// forms. One with a `default` says itself what no value means.
fn numbers_a_form_may_drop(http: &HttpTrigger) -> Vec<String> {
    let takes_forms = http.accept.as_deref().is_none_or(|kind| kind == "*/*");
    let Some(body) = http.body.as_ref().filter(|_| takes_forms) else {
        return Vec::new();
    };
    let may_drop = |name: &str, field: &JsonSchema| {
        let kinds = field.schema_type.as_ref().map(SchemaType::kinds);
        let kinds = kinds.unwrap_or_default();
        let number = kinds.contains(&"integer") || kinds.contains(&"number");
        let nullable = kinds.contains(&"null");
        let required = body.required.iter().flatten().any(|r| r == name);
        // The default fills a field that was left out, never one that is null.
        let filled = required || field.default.is_some();
        number && !kinds.contains(&"string") && (nullable || !filled)
    };
    let fields = body.properties.iter().flatten();
    fields
        .filter(|(name, field)| may_drop(name, field))
        .map(|(name, _)| format!("\"{name}\""))
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::schema::JsonSchema;

    fn contract(id: &str, effects: &[&str], errors: &[&str]) -> (String, NodeContract) {
        let any = JsonSchema::object(BTreeMap::new(), vec![]);
        let mut c = NodeContract::new(id, any.clone(), any);
        c.effects = effects.iter().map(|e| (*e).to_owned()).collect();
        c.errors = errors.iter().map(|e| (*e).to_owned()).collect();
        (id.to_owned(), c)
    }

    #[test]
    fn a_kept_write_inside_a_transaction_is_a_finding() {
        let mut contracts = contracts();
        let (id, mut check) = contract("auth/check@1", &["db"], &["wrong"]);
        check.keeps_writes = vec!["wrong".to_owned()];
        contracts.insert(id, check);
        let step = json!({ "name": "check", "node": "auth/check@1", "inputs": {} });
        let inside = json!([{ "transaction": "t", "steps": [step] }]);
        let verify = |steps: Value| {
            let doc = json!({ "name": "w", "version": "1.0.0", "steps": steps });
            let workflow = serde_json::from_value(doc).unwrap_or_else(|_| unreachable_workflow());
            verify_workflows(&[("workflows/w@1".to_owned(), workflow)], &contracts)
        };
        let found = verify(inside);
        assert_eq!(rules(&found), [RULE_KEPT_WRITES]);
        assert_eq!(found[0].path, "transaction \"t\" -> step \"check\"");
        assert_eq!(rules(&verify(json!([step]))), [] as [&str; 0]);
    }

    fn contracts() -> BTreeMap<String, NodeContract> {
        BTreeMap::from([
            contract("psp/charge@1", &["network", "payment"], &["card_declined"]),
            contract("shop/reserve@1", &["db"], &["out_of_stock"]),
            contract("mail/send@1", &["email"], &[]),
        ])
    }

    fn run(raw: Value) -> Vec<Finding> {
        let workflow: Workflow = serde_json::from_value(raw).unwrap_or_else(|_| Workflow {
            input: None,
            schema: None,
            name: "broken".to_owned(),
            description: None,
            version: None,
            trigger: None,
            steps: Vec::new(),
            result: None,
            response: None,
            tags: std::collections::BTreeMap::new(),
            timeout: None,
            never_store: false,
            continuous: false,
        });
        verify_workflows(&[("workflows/pay@1".to_owned(), workflow)], &contracts())
    }

    const NONE: Vec<Finding> = Vec::new();

    fn rules(findings: &[Finding]) -> Vec<&'static str> {
        findings.iter().map(|f| f.rule).collect()
    }

    const GUARDED: &str = r#"{ "http": { "method": "POST", "path": "/pay",
        "errors": { "card_declined": 402, "out_of_stock": 409 },
        "idempotency": { "required": true }, "rateLimit": { "limit": 10, "per": "1m" } } }"#;

    fn guarded() -> Value {
        serde_json::from_str(GUARDED).unwrap_or(Value::Null)
    }

    #[test]
    fn an_effect_before_a_failing_step_needs_an_undo() {
        let steps = json!([
            { "name": "charge", "node": "psp/charge@1" },
            { "name": "reserve", "node": "shop/reserve@1" }
        ]);
        let found = run(json!({ "name": "pay", "trigger": guarded(), "steps": steps }));
        assert_eq!(rules(&found), [RULE_NO_UNDO]);
        assert!(
            found[0]
                .path
                .contains("step \"charge\" (network, payment) -> step \"reserve\"")
        );
        assert!(found[0].message.contains("out_of_stock"));

        let fixed = json!([
            { "name": "charge", "node": "psp/charge@1", "undo": [{ "name": "refund", "node": "mail/send@1" }] },
            { "name": "reserve", "node": "shop/reserve@1" }
        ]);
        assert_eq!(
            run(json!({ "name": "pay", "trigger": guarded(), "steps": fixed })),
            NONE
        );
        let reordered = json!([
            { "name": "reserve", "node": "shop/reserve@1" },
            { "name": "charge", "node": "psp/charge@1" }
        ]);
        assert_eq!(
            run(json!({ "name": "pay", "trigger": guarded(), "steps": reordered })),
            NONE
        );
    }

    #[test]
    fn a_branch_is_named_in_the_path_and_on_error_handles_the_failure() {
        let steps = json!([
            { "conditions": [ { "if": "${request.body.notify}", "steps": [ { "name": "mail", "node": "mail/send@1" } ] } ] },
            { "fail": "too_late", "if": "${request.body.late}" }
        ]);
        let found = run(json!({ "name": "n", "steps": steps }));
        assert_eq!(rules(&found), [RULE_NO_UNDO]);
        assert!(
            found[0]
                .path
                .starts_with("if ${request.body.notify} -> step \"mail\""),
            "{}",
            found[0].path
        );

        let handled = json!([
            { "name": "mail", "node": "mail/send@1" },
            { "name": "reserve", "node": "shop/reserve@1", "onError": [ { "name": "log", "node": "shop/reserve@1", "onError": [] } ] }
        ]);
        assert_eq!(run(json!({ "name": "n", "steps": handled })), NONE);
    }

    #[test]
    fn no_step_runs_after_the_on_error_of_a_step_that_failed() {
        let charge = json!({ "name": "charge", "node": "psp/charge@1", "onError": [
            { "name": "tell", "node": "mail/send@1" } ] });
        let refuse = json!({ "fail": "too_late", "if": "${request.body.late}" });
        let steps = |charge: &Value, then: &Value| {
            let doc = json!({ "name": "n", "steps": [charge, then] });
            run(doc)
                .into_iter()
                .map(|f| f.step.unwrap_or_default())
                .collect::<Vec<_>>()
        };
        // The charge itself is open when the run goes on; the mail was sent only where it ended.
        assert_eq!(steps(&charge, &refuse), ["charge"]);
        // A step that fails among the `onError` ones still leaves the mail behind.
        let mut both = charge;
        both["onError"] =
            json!([both["onError"][0], { "name": "reserve", "node": "shop/reserve@1" }]);
        assert_eq!(steps(&both, &refuse), ["charge", "tell"]);
    }

    #[test]
    fn money_routes_need_idempotency_and_a_rate_limit() {
        let steps = json!([{ "name": "charge", "node": "psp/charge@1" }]);
        let bare = json!({ "http": { "method": "POST", "path": "/pay", "errors": { "card_declined": 402 } } });
        let found = run(json!({ "name": "pay", "trigger": bare, "steps": steps }));
        assert_eq!(rules(&found), [RULE_MONEY_GUARD]);
        assert!(found[0].message.contains("idempotency") && found[0].message.contains("rateLimit"));
        assert_eq!(
            run(json!({ "name": "pay", "trigger": guarded(), "steps": steps })),
            NONE
        );
    }

    #[test]
    fn a_money_route_says_what_an_empty_amount_in_a_form_means() {
        let found = |amount: Value, required: Value, accept: Option<&str>| {
            let mut trigger = guarded();
            trigger["http"]["body"] = json!({ "type": "object", "required": required,
                "properties": { "amount": amount, "note": { "type": "string" } } });
            if let Some(kind) = accept {
                trigger["http"]["accept"] = json!(kind);
            }
            let steps = json!([{ "name": "charge", "node": "psp/charge@1" }]);
            run(json!({ "name": "pay", "trigger": trigger, "steps": steps }))
        };
        let number = || json!({ "type": "integer" });
        for amount in [number(), json!({ "type": ["integer", "null"] })] {
            let warned = found(amount, json!([]), None);
            assert_eq!(rules(&warned), [RULE_MONEY_GUARD]);
            assert!(
                warned[0].message.contains("\"amount\""),
                "{}",
                warned[0].message
            );
        }
        assert_eq!(found(number(), json!(["amount"]), None), NONE);
        assert_eq!(found(number(), json!([]), Some("application/json")), NONE);
        // An empty input of a field that takes null is null, required or not.
        let nullable = json!({ "type": ["integer", "null"] });
        assert_eq!(
            rules(&found(nullable, json!(["amount"]), None)),
            [RULE_MONEY_GUARD]
        );
        let one = json!({ "type": "integer", "default": 1 });
        assert_eq!(found(one, json!([]), None), NONE);
        assert_eq!(found(json!({ "type": "string" }), json!([]), None), NONE);
    }

    /// Hybrid Pay's refund route: its nodes write rows and send with `http`, never `payment`.
    #[test]
    fn a_route_that_requires_a_key_is_a_money_route_for_an_empty_amount() {
        let found = |required: bool| {
            let mut trigger = guarded();
            trigger["http"]["idempotency"]["required"] = json!(required);
            trigger["http"]["body"] = json!({ "type": "object",
                "properties": { "amount": { "type": "integer" } } });
            let steps = json!([{ "name": "open", "node": "shop/reserve@1" }]);
            run(json!({ "name": "refund", "trigger": trigger, "steps": steps }))
        };
        let warned = found(true);
        assert_eq!(rules(&warned), [RULE_MONEY_GUARD]);
        assert!(warned[0].message.contains("Idempotency-Key"));
        assert_eq!(found(false), NONE);
    }

    #[test]
    fn a_named_limit_over_the_route_is_its_rate_limit() {
        let mut trigger = guarded();
        if let Some(http) = trigger["http"].as_object_mut() {
            http.remove("rateLimit");
        }
        let steps = json!([{ "name": "charge", "node": "psp/charge@1" }]);
        let mut workflow: Workflow =
            serde_json::from_value(json!({ "name": "pay", "trigger": trigger, "steps": steps }))
                .unwrap_or_else(|_| unreachable_workflow());
        let found = |wf: &Workflow| {
            verify_workflows(&[("workflows/pay@1".to_owned(), wf.clone())], &contracts())
        };
        assert_eq!(rules(&found(&workflow)), [RULE_MONEY_GUARD]);
        if let Some(http) = workflow.trigger.as_mut().and_then(|t| t.http.as_mut()) {
            http.named_limit = true;
        }
        assert_eq!(found(&workflow), NONE);
    }

    #[test]
    fn a_wait_without_timeout_and_code_after_a_fail_are_reported() {
        let steps = json!([
            { "name": "approval", "wait": { "event": "approved" } },
            { "fail": "nope" },
            { "name": "never", "node": "mail/send@1" }
        ]);
        let found = run(json!({ "name": "w", "steps": steps }));
        assert_eq!(rules(&found), [RULE_UNREACHABLE, RULE_WAIT_FOREVER]);
        assert!(found[0].path.ends_with("step \"never\""));
        let timed =
            json!([{ "name": "approval", "wait": { "event": "approved", "timeout": "1d" } }]);
        assert_eq!(run(json!({ "name": "w", "steps": timed })), NONE);
        let open = json!([{ "name": "approval", "wait": { "event": "approved" } }]);
        let whole = json!({ "name": "w", "timeout": "1d", "steps": open });
        assert_eq!(run(whole), NONE);
        let running = json!({ "name": "w", "timeout": { "running": "1h" }, "steps": open });
        assert_eq!(rules(&run(running)), [RULE_WAIT_FOREVER]);
    }

    #[test]
    fn a_stream_that_never_gives_up_on_a_record_is_reported() {
        let mut trigger = json!({ "stream": { "name": "orders", "group": "billing" } });
        let of = |trigger: &serde_json::Value| {
            run(json!({ "name": "w", "trigger": trigger, "steps": [] }))
        };
        assert_eq!(rules(&of(&trigger)), [RULE_BLOCKED_STREAM]);
        trigger["stream"]["maxAttempts"] = json!(10);
        assert_eq!(of(&trigger), NONE);
    }

    #[test]
    fn a_called_workflow_brings_its_effects_and_errors() {
        let inner: Workflow = serde_json::from_value(json!({ "name": "charge",
            "steps": [{ "name": "charge", "node": "psp/charge@1" }] }))
        .unwrap_or_else(|_| unreachable_workflow());
        let outer: Workflow =
            serde_json::from_value(json!({ "name": "checkout", "trigger": guarded(),
            "steps": [
                { "name": "pay", "node": "workflows/charge@1" },
                { "name": "reserve", "node": "shop/reserve@1" }
            ] }))
            .unwrap_or_else(|_| unreachable_workflow());
        let found = verify_workflows(
            &[
                ("workflows/charge@1".to_owned(), inner),
                ("workflows/checkout@1".to_owned(), outer),
            ],
            &contracts(),
        );
        assert_eq!(rules(&found), [RULE_NO_UNDO]);
        assert_eq!(found[0].workflow, "workflows/checkout@1");
    }

    fn unreachable_workflow() -> Workflow {
        Workflow {
            input: None,
            schema: None,
            name: "x".to_owned(),
            description: None,
            version: None,
            trigger: None,
            steps: Vec::new(),
            result: None,
            response: None,
            tags: std::collections::BTreeMap::new(),
            timeout: None,
            never_store: false,
            continuous: false,
        }
    }
}
