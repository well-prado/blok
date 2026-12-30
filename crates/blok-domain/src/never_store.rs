//! `"neverStore": true` on a workflow or a step (BLOK-750, ADR 0083): the host keeps that it ran,
//! when, how big its values were and its error code, and none of the values.
//!
//! What a run did not store it cannot read again after a crash, so what would need it is refused
//! here, before the project loads, and what may leave a copy elsewhere is warned about.

use std::collections::{BTreeMap, BTreeSet};
use std::io;

use serde_json::{Value, json};

use crate::checker::NodeShape;
use crate::contract::{DB_READ, DB_TOUCH, KV_READ, STREAM_SOURCE};
use crate::error::{CODE_OUTPUT_NOT_KEPT, NEVER_STORED_TEXT};
use crate::expr::{Scope, TemplatePart, parse_template};
use crate::ir::{Branch, Entry, Step, WaitEntry, Workflow};
use crate::problem::{Code, Problem};
use crate::verify::{Finding, reads_only};

/// The only key of what stands where a value was not stored.
pub const NEVER_STORED: &str = "$blokNeverStored";
pub const RULE_STORED_COPY: &str = "stored-copy";
pub const RULE_NOT_RESUMED: &str = "not-resumed";

const START: &str = "run/start@1";
/// Nodes that keep what they are given in a table of BLOK.
const KEEPERS: &[&str] = &[
    "queue/enqueue@1",
    "stream/append@1",
    "stream/append-batch@1",
    "run/signal@1",
    START,
];

/// What is stored in place of `value`: how many bytes it had as JSON.
#[must_use]
pub fn never_stored(value: &Value) -> Value {
    json!({ NEVER_STORED: { "bytes": json_bytes(value) } })
}

/// What a run that goes on has in the place of a value it read again: `why` says what became of it,
/// never what it was.
#[must_use]
pub fn read_no_more(why: &str) -> Value {
    json!({ NEVER_STORED: { "why": why } })
}

/// Why the value `marker` stands for is gone, when that is known.
#[must_use]
pub fn why_gone(marker: &Value) -> Option<&str> {
    match marker {
        Value::Array(items) => items.iter().find_map(why_gone),
        marker => marker.get(NEVER_STORED)?.get("why")?.as_str(),
    }
}

/// Whether `value` stands for one that was not stored, or is a list that holds one (an `each`).
#[must_use]
pub fn is_never_stored(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.len() == 1 && map.contains_key(NEVER_STORED),
        Value::Array(items) => items.iter().any(is_never_stored),
        _ => false,
    }
}

/// The marker `value` is, or holds at any depth.
fn marker_in(value: &Value) -> Option<&Value> {
    match value {
        value if is_never_stored(value) => Some(value),
        Value::Object(map) => map.values().find_map(marker_in),
        Value::Array(items) => items.iter().find_map(marker_in),
        _ => None,
    }
}

/// What stands for the first value the texts of `value` read that is gone. A `whole` one that only
/// holds something gone, as an error without its text, is gone for who reads all of it, and not for a
/// condition, which asks whether it is there.
#[must_use]
pub fn first_gone(value: &Value, scope: &Scope, whole: bool) -> Option<Value> {
    let gone = |path: &[String]| {
        let (root, rest) = path.split_first()?;
        let mut at = scope.get_root(root)?;
        for field in rest {
            at = match at {
                gone if is_never_stored(gone) => return Some(gone.clone()),
                Value::Object(map) => map.get(field)?,
                Value::Array(items) => items.get(field.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        let found = if whole {
            marker_in(at)
        } else {
            Some(at).filter(|at| is_never_stored(at))
        };
        found.cloned()
    };
    match value {
        Value::String(text) => parse_template(text)
            .ok()?
            .iter()
            .find_map(|part| match part {
                TemplatePart::Path(path) => gone(path),
                TemplatePart::Literal(_) => None,
            }),
        Value::Array(items) => items.iter().find_map(|item| first_gone(item, scope, whole)),
        Value::Object(map) => map.values().find_map(|item| first_gone(item, scope, whole)),
        _ => None,
    }
}

/// An error a `catch` took, as the entries after it read it: its text and details are gone when the
/// journal gave it back without them. Its code and node stay.
#[must_use]
pub fn caught_again(mut error: Value) -> Value {
    if error["message"] == NEVER_STORED_TEXT {
        for field in ["message", "details"] {
            error[field] = read_no_more("was part of its error");
        }
    }
    error
}

/// The length of `value` as JSON, counted without building the text.
#[must_use]
pub fn json_bytes(value: &Value) -> u64 {
    struct Count(u64);
    impl io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0 += buf.len() as u64;
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    // Counting never fails.
    let _ = serde_json::to_writer(&mut count, value);
    count.0
}

/// The first name of every `${..}` in a template or a condition.
fn roots(text: &str) -> impl Iterator<Item = &str> {
    text.split("${").skip(1).map(|rest| {
        let is_name = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
        let end = rest.find(|c| !is_name(c)).unwrap_or(rest.len());
        rest.get(..end).unwrap_or_default()
    })
}

/// Whether a text inside `value` reads one of the names `is` holds for.
pub fn reads_name(value: &Value, is: &dyn Fn(&str) -> bool) -> bool {
    match value {
        Value::String(text) => roots(text).any(is),
        Value::Array(items) => items.iter().any(|item| reads_name(item, is)),
        Value::Object(map) => map.values().any(|item| reads_name(item, is)),
        _ => false,
    }
}

fn text_reads(text: Option<&String>, is: &dyn Fn(&str) -> bool) -> bool {
    text.is_some_and(|text| roots(text).any(is))
}

/// What a step gives its node: its inputs and the connection fields it fills from a row.
#[must_use]
pub fn step_reads(step: &Step, is: &dyn Fn(&str) -> bool) -> bool {
    step.inputs.iter().any(|(_, value)| reads_name(value, is))
        || (!step.sealed.is_empty()
            && reads_name(&serde_json::to_value(&step.sealed).unwrap_or_default(), is))
}

/// Whether `text` reads one of `errors` by more than its code and node.
fn says_error(errors: &BTreeSet<String>, text: &str) -> bool {
    let whole = |name: &String| text.contains(&format!("${{{name}}}"));
    errors.iter().any(whole) || says_text(errors, text)
}

/// Whether `text` reads the text or the details of one of `errors`. All of one may only be asked for
/// with `!= null`.
fn says_text(errors: &BTreeSet<String>, text: &str) -> bool {
    errors.iter().any(|name| {
        [".message", ".details"]
            .iter()
            .any(|part| text.contains(&format!("${{{name}{part}")))
    })
}

/// The lists of entries directly inside `entry`.
fn inner(entry: &Entry) -> Vec<&[Entry]> {
    match entry {
        Entry::Step(step) => [&step.on_error, &step.undo]
            .into_iter()
            .filter_map(|list| list.as_deref())
            .collect(),
        Entry::Conditions { conditions } => conditions
            .iter()
            .map(|(Branch::If { steps, .. } | Branch::Else { steps })| steps.as_slice())
            .collect(),
        Entry::Parallel { parallel } => vec![parallel],
        Entry::Transaction(block) => vec![&block.steps],
        Entry::Wait(_) | Entry::Fail(_) => Vec::new(),
    }
}

fn any_step(entries: &[Entry], is: &mut dyn FnMut(&Step) -> bool) -> bool {
    entries.iter().any(|entry| {
        matches!(entry, Entry::Step(step) if is(step))
            || inner(entry).into_iter().any(|list| any_step(list, is))
    })
}

/// Whether the workflow, or a step of it, has `neverStore`.
#[must_use]
pub fn holds_back(workflow: &Workflow) -> bool {
    workflow.never_store || any_step(&workflow.steps, &mut |step| step.never_store)
}

/// Whether what `workflow` answers is not stored: it has `neverStore`, or its answer reads a step
/// that has it. `called` says so of the workflow a step runs.
#[must_use]
pub fn answer_not_stored(workflow: &Workflow, called: &dyn Fn(&str) -> bool) -> bool {
    if workflow.never_store {
        return true;
    }
    let mut names = BTreeSet::new();
    any_step(&workflow.steps, &mut |step| {
        if step.never_store || called(&step.node) {
            names.insert(step.name.clone());
        }
        false
    });
    if names.is_empty() {
        return false;
    }
    let last = |entries: &[Entry]| {
        let last = entries.last().map(std::slice::from_ref).unwrap_or_default();
        any_step(last, &mut |step| names.contains(&step.name))
    };
    let is = |root: &str| names.contains(root) || (root == "prev" && last(&workflow.steps));
    let response = workflow.response.as_ref();
    let response = response.and_then(|response| serde_json::to_value(response).ok());
    response.is_some_and(|response| reads_name(&response, &is))
        || match &workflow.result {
            Some(result) => reads_name(result, &is),
            None => last(&workflow.steps),
        }
}

/// The ids of `workflows` whose answer is not stored, over the workflows they call.
#[must_use]
pub fn answers_not_stored(workflows: &BTreeMap<&str, &Workflow>) -> BTreeSet<String> {
    let mut held = BTreeSet::new();
    loop {
        let called = |id: &str| held.contains(id);
        let new = workflows.iter().filter(|(id, _)| !called(id));
        let new: Vec<String> = new
            .filter(|(_, wf)| answer_not_stored(wf, &called))
            .map(|(id, _)| (*id).to_owned())
            .collect();
        if new.is_empty() {
            return held;
        }
        held.extend(new);
    }
}

/// The workflows of a project and what its nodes do, as these rules look at them.
struct Project<'a> {
    workflows: BTreeMap<&'a str, &'a Workflow>,
    /// The ones whose answer is not stored.
    held: BTreeSet<String>,
    effects: &'a dyn Fn(&str) -> Option<Vec<String>>,
}

impl<'a> Project<'a> {
    fn new(
        workflows: &'a [(String, Workflow)],
        effects: &'a dyn Fn(&str) -> Option<Vec<String>>,
    ) -> Self {
        let workflows = workflows.iter().map(|(id, wf)| (id.as_str(), wf)).collect();
        Self {
            held: answers_not_stored(&workflows),
            workflows,
            effects,
        }
    }

    fn holds(&self, step: &Step) -> bool {
        step.never_store || self.held.contains(&step.node)
    }

    /// Whether the step leaves something behind, so a resumed run never runs it again.
    fn lasts(&self, step: &Step) -> bool {
        let mut seen = BTreeSet::new();
        self.lasts_in(step, &mut seen)
    }

    fn lasts_in(&self, step: &Step, seen: &mut BTreeSet<String>) -> bool {
        if step.off || reads_only(step) {
            return false;
        }
        if let Some(wf) = self.workflows.get(step.node.as_str()) {
            return seen.insert(step.node.clone())
                && any_step(&wf.steps, &mut |inside| self.lasts_in(inside, seen));
        }
        let again = [DB_READ, KV_READ, DB_TOUCH, STREAM_SOURCE];
        (self.effects)(&step.node).is_none_or(|effects| {
            effects
                .iter()
                .filter(|e| !again.contains(&e.as_str()))
                .any(|e| e.rsplit_once('.').is_none_or(|(_, kind)| kind != "read"))
        })
    }

    /// The workflow `id` and every one its steps call.
    fn reached(&self, id: &str) -> BTreeSet<&'a str> {
        let mut found = BTreeSet::new();
        let mut todo = vec![id.to_owned()];
        while let Some(id) = todo.pop() {
            let Some((id, wf)) = self.workflows.get_key_value(id.as_str()) else {
                continue;
            };
            if found.insert(*id) {
                any_step(&wf.steps, &mut |step| {
                    todo.push(step.node.clone());
                    false
                });
            }
        }
        found
    }

    /// The workflows a run that can be resumed executes: the ones without `neverStore`, and what
    /// they call.
    fn resumed(&self) -> BTreeSet<&'a str> {
        let whole = self.workflows.iter().filter(|(_, wf)| !wf.never_store);
        whole.flat_map(|(id, _)| self.reached(id)).collect()
    }
}

/// What a workflow with `neverStore` would need its stored values for.
pub(crate) fn check(
    workflows: &[(String, Workflow)],
    node: &dyn Fn(&str) -> Option<NodeShape>,
    problems: &mut Vec<Problem>,
) {
    if !workflows.iter().any(|(_, wf)| holds_back(wf)) {
        return;
    }
    let effects = |id: &str| node(id).map(|shape| shape.effects);
    let project = Project::new(workflows, &effects);
    let resumed = project.resumed();
    for (id, wf) in workflows {
        if wf.never_store {
            whole_run(id, wf, &project, problems);
        } else {
            answers_again(id, wf, &project, problems);
        }
        started_runs(id, wf, &project, problems);
        taken(id, wf, problems);
        if resumed.contains(id.as_str()) {
            let mut calls = Vec::new();
            let given = BTreeSet::new();
            problems.extend(walked((id, wf), &project, (given, false), &mut calls));
            given_on(id, &project, calls, problems);
        }
    }
}

fn refused(id: &str, field: &str, why: &str) -> Problem {
    Problem::in_field(Code::NeverStored, id, field, format!("{id}: {why}"))
}

/// An idempotent tool answers a call made again with the run's stored answer.
fn answers_again(id: &str, wf: &Workflow, project: &Project<'_>, problems: &mut Vec<Problem>) {
    let mcp = wf.trigger.as_ref().and_then(|t| t.mcp.as_ref());
    if mcp.is_some_and(|mcp| mcp.idempotent) && project.held.contains(id) {
        let line = "the tool is \"idempotent\", so a call made again is answered with the stored result, and its result reads a step with \"neverStore\". Answer with something else, or take \"idempotent\" out.";
        problems.push(refused(id, "trigger.mcp.idempotent", line));
    }
}

/// What a run without a value it needs ends with is taken by nobody.
fn taken(id: &str, wf: &Workflow, problems: &mut Vec<Problem>) {
    any_step(&wf.steps, &mut |step| {
        let codes = step
            .catch
            .iter()
            .flat_map(|catch| catch.codes.iter().flatten());
        if codes.into_iter().any(|code| code == CODE_OUTPUT_NOT_KEPT) {
            let line = format!(
                "the \"catch\" of step \"{}\" names \"{CODE_OUTPUT_NOT_KEPT}\", which no \"catch\" takes: the run would go on without what it left out. Take it out of the list.",
                step.name
            );
            let problem = refused(id, "catch.codes", &line);
            problems.push(problem.in_step(Some(&step.name), wf));
        }
        false
    });
    let http = wf.trigger.as_ref().and_then(|t| t.http.as_ref());
    let again = http.and_then(|http| http.idempotency.as_ref());
    if again.is_some_and(|i| i.retry_on.iter().any(|code| code == CODE_OUTPUT_NOT_KEPT)) {
        let line = format!(
            "idempotency.retryOn names \"{CODE_OUTPUT_NOT_KEPT}\", and a run that ends so has done part of its work: the same key would do it twice. Take it out of the list."
        );
        problems.push(refused(id, "trigger.http.idempotency.retryOn", &line));
    }
}

/// `run/start@1` of a workflow with `neverStore`: a worker starts a child from its stored request.
fn started_runs(id: &str, wf: &Workflow, project: &Project<'_>, problems: &mut Vec<Problem>) {
    any_step(&wf.steps, &mut |step| {
        let named = step.inputs.get("workflow").and_then(Value::as_str);
        let named = named.filter(|_| step.node == START && !step.off);
        if let Some(child) = named
            && project
                .workflows
                .get(child)
                .is_some_and(|wf| wf.never_store)
        {
            let line = format!(
                "step \"{}\" starts {child}, which has \"neverStore\", and a child run starts from its stored request. Run it as a step, or put \"neverStore\" on its steps.",
                step.name
            );
            let problem = refused(id, "inputs.workflow", &line);
            problems.push(problem.in_step(Some(&step.name), wf));
        }
        false
    });
}

/// The triggers whose runs start from, or are answered again with, something stored.
fn stored_trigger(wf: &Workflow) -> Option<(&'static str, &'static str)> {
    let trigger = wf.trigger.as_ref()?;
    let from_row = [
        (
            "trigger.queue",
            trigger.queue.is_some(),
            "a queue keeps each job's body, its dead letters too",
        ),
        (
            "trigger.stream",
            trigger.stream.is_some(),
            "a stream keeps each record",
        ),
        (
            "trigger.runs",
            trigger.runs.is_some(),
            "a run of it starts from a stored row",
        ),
        (
            "trigger.release",
            trigger.release.is_some(),
            "a run of it starts from a stored row",
        ),
    ];
    if let Some((field, _, why)) = from_row.into_iter().find(|(_, is, _)| *is) {
        return Some((field, why));
    }
    if trigger.mcp.as_ref().is_some_and(|mcp| mcp.idempotent) {
        return Some((
            "trigger.mcp.idempotent",
            "a call made again is answered with the stored result",
        ));
    }
    let hands_on = trigger
        .http
        .as_ref()
        .is_some_and(|http| http.refused.is_some());
    hands_on.then_some((
        "trigger.http.refused",
        "it hands the body of a refused request to another workflow",
    ))
}

fn whole_run(id: &str, wf: &Workflow, project: &Project<'_>, problems: &mut Vec<Problem>) {
    if let Some((field, why)) = stored_trigger(wf) {
        let line = format!(
            "the workflow has \"neverStore\", and {why}. Pass a reference to the content instead, and put \"neverStore\" on the steps that hold it."
        );
        problems.push(refused(id, field, &line));
    }
    for (name, template) in &wf.tags {
        if roots(template).any(|root| root != "auth" && root != "env") {
            let line = format!(
                "tags.{name} is stored in clear, and the workflow has \"neverStore\". A tag of it reads only auth and env."
            );
            problems.push(refused(id, &format!("tags.{name}"), &line));
        }
    }
    for reached in project.reached(id) {
        let Some(called) = project.workflows.get(reached) else {
            continue;
        };
        let mut needs = Vec::new();
        needs_resuming(&called.steps, &mut needs);
        for (what, step) in needs {
            let at = if reached == id {
                String::new()
            } else {
                format!(" in {reached}")
            };
            let line = format!(
                "the workflow has \"neverStore\", so its run is never resumed, and {what}{at} needs that. Put \"neverStore\" on the steps that hold the content instead."
            );
            let step = (reached == id).then_some(step).flatten();
            problems.push(refused(id, "steps", &line).in_step(step.as_deref(), wf));
        }
    }
}

/// The entries that need a run which goes on later: what each is, and its step.
fn needs_resuming(entries: &[Entry], found: &mut Vec<(String, Option<String>)>) {
    for entry in entries {
        match entry {
            Entry::Wait(wait) => {
                let name = wait.name.as_deref().unwrap_or("wait");
                found.push((format!("the wait \"{name}\""), wait.name.clone()));
            }
            Entry::Step(step) if step.off => continue,
            Entry::Step(step) => {
                if step.undo.as_ref().is_some_and(|undo| !undo.is_empty()) {
                    let what = format!("the \"undo\" of step \"{}\"", step.name);
                    found.push((what, Some(step.name.clone())));
                }
                if step.node == START && step.inputs.get("wait") != Some(&Value::Bool(false)) {
                    let what =
                        format!("step \"{}\", which waits for the run it starts,", step.name);
                    found.push((what, Some(step.name.clone())));
                }
            }
            _ => {}
        }
        for list in inner(entry) {
            needs_resuming(list, found);
        }
    }
}

/// A called workflow, the fields of its request it is given out of what is not stored, and whether the
/// step that calls it has `neverStore`: then no step of it stores anything, however deep.
type Given = (String, BTreeSet<String>, bool);

/// Follows what `id` gives the workflows it calls: an `undo` or a `wait` in one of them that reads it
/// from its request is as much without it as one of `id` itself.
fn given_on(id: &str, project: &Project<'_>, mut calls: Vec<Given>, problems: &mut Vec<Problem>) {
    let mut seen = BTreeSet::new();
    while let Some((called, given, marked)) = calls.pop() {
        let Some((called, wf)) = project.workflows.get_key_value(called.as_str()) else {
            continue;
        };
        if !seen.insert((*called, given.clone(), marked)) {
            continue;
        }
        // What it does with its own steps is told of it already.
        let nothing = (BTreeSet::new(), false);
        let own = walked((called, wf), project, nothing, &mut Vec::new());
        let own: BTreeSet<String> = own.iter().map(ToString::to_string).collect();
        let found = walked((called, wf), project, (given, marked), &mut calls);
        let lines = found.iter().map(ToString::to_string);
        let by = if marked {
            " for a step with \"neverStore\","
        } else {
            ""
        };
        problems.extend(
            lines
                .filter(|line| !own.contains(line))
                .map(|line| refused(id, "steps", &format!("it runs{by} {line}"))),
        );
    }
}

/// What the workflow `id` may not do, given the fields of its request in `given` out of what is not
/// stored, and, when `marked`, by a step with `neverStore`. The workflows it calls go to `calls`.
fn walked(
    (id, wf): (&str, &Workflow),
    project: &Project<'_>,
    (given, marked): (BTreeSet<String>, bool),
    calls: &mut Vec<Given>,
) -> Vec<Problem> {
    let mut problems = Vec::new();
    let mut walk = Walk {
        id,
        wf,
        project,
        held: BTreeSet::new(),
        lasting: BTreeSet::new(),
        prev: None,
        errors: BTreeSet::new(),
        given,
        marked,
        item: false,
        calls,
        problems: &mut problems,
    };
    walk.entries(&wf.steps, false);
    if !marked {
        walk.tags();
    }
    problems
}

/// Says that a problem is with what the caller gave.
const GIVEN: &str = "what its caller read with \"neverStore\"";

/// Goes over a workflow whose run may be resumed, for what reads a value that will not be there.
struct Walk<'a, 'p> {
    id: &'a str,
    wf: &'a Workflow,
    project: &'a Project<'a>,
    /// Steps that store no output.
    held: BTreeSet<String>,
    /// The ones of `held` a resumed run does not run again.
    lasting: BTreeSet<String>,
    prev: Option<String>,
    /// The names of the errors a `catch` took from `held`: their text is not stored either.
    errors: BTreeSet<String>,
    /// The fields of `request.body` its caller gave it out of what is not stored; empty for one that is
    /// looked at by itself.
    given: BTreeSet<String>,
    /// A step with `neverStore` calls it, so each of its steps is as one that has it.
    marked: bool,
    /// Inside a step whose `each` goes over such a value: `${item}` is one too.
    item: bool,
    /// The workflows it calls with such values.
    calls: &'p mut Vec<Given>,
    problems: &'p mut Vec<Problem>,
}

impl Walk<'_, '_> {
    fn is(&self, root: &str, of: &BTreeSet<String>) -> bool {
        let name = if root == "prev" {
            self.prev.as_deref().unwrap_or_default()
        } else {
            root
        };
        of.contains(name)
    }

    /// Whether a text of `value` reads one of the fields the caller gave out of what is not stored.
    fn reads_given(&self, value: &Value) -> bool {
        !self.given.is_empty()
            && match value {
                Value::String(text) => text.split("${request").skip(1).any(|rest| {
                    let Some(rest) = rest.strip_prefix(".body") else {
                        // Its address and its caller are no part of the body; anything else may be all of it.
                        return !rest.starts_with(".ip") && !rest.starts_with(".params");
                    };
                    let rest = rest.trim_start_matches(['.', '[', '\'', '"']);
                    let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-'));
                    let field = rest.get(..end.unwrap_or(rest.len())).unwrap_or_default();
                    field.is_empty() || self.given.contains(field)
                }),
                Value::Array(items) => items.iter().any(|item| self.reads_given(item)),
                Value::Object(map) => map.values().any(|item| self.reads_given(item)),
                _ => false,
            }
    }

    /// Whether `value` reads anything that is not stored.
    fn reads_held(&self, value: &Value) -> bool {
        let held = |root: &str| self.is(root, &self.held) || (self.item && root == "item");
        reads_name(value, &held) || self.reads_given(value)
    }

    /// Notes what a step gives the workflow it runs.
    fn call(&mut self, step: &Step) {
        let fields = step.inputs.iter();
        let fields: BTreeSet<String> = fields
            .filter(|(_, value)| self.reads_held(value))
            .map(|(name, _)| name.clone())
            .collect();
        let marked = self.marked || step.never_store;
        if marked || !fields.is_empty() {
            self.calls.push((step.node.clone(), fields, marked));
        }
    }

    fn refuse(&mut self, step: Option<&str>, field: &str, what: &str) {
        let line = format!(
            "{what} reads a step that has \"neverStore\" and leaves something behind. After a crash that step does not run again and its output is gone, so the run could not tell what it did. Read what you need from a step that stores its output, or that only reads."
        );
        let problem = refused(self.id, field, &line).in_step(step, self.wf);
        self.problems.push(problem);
    }

    fn entries(&mut self, entries: &[Entry], in_block: bool) {
        for entry in entries {
            match entry {
                Entry::Step(step) if step.off => {}
                Entry::Step(step) => self.step(step, in_block),
                Entry::Conditions { conditions } => {
                    for branch in conditions {
                        let steps = match branch {
                            Branch::If { condition, steps } => {
                                self.decides(None, "if", "a condition", Some(condition));
                                steps
                            }
                            Branch::Else { steps } => steps,
                        };
                        self.entries(steps, in_block);
                    }
                }
                Entry::Parallel { parallel } => self.entries(parallel, in_block),
                Entry::Transaction(block) => self.entries(&block.steps, true),
                Entry::Fail(fail) => {
                    let what = format!("the \"if\" of the fail \"{}\"", fail.fail);
                    self.decides(None, "if", &what, fail.condition.as_ref());
                }
                Entry::Wait(wait) => self.wait(wait),
            }
        }
    }

    fn wait(&mut self, wait: &WaitEntry) {
        let spec = &wait.wait;
        let texts = [&spec.duration, &spec.until, &spec.event, &spec.timeout];
        let mut texts = texts.into_iter().flatten();
        let texts: Vec<Value> = texts.by_ref().map(|text| json!(text)).collect();
        let texts = Value::Array(texts);
        let says = says_error(&self.errors, &texts.to_string());
        if says || self.reads_held(&texts) {
            let given = self.reads_given(&texts);
            self.refuse_changed(wait.name.as_deref(), "wait", "a wait", given);
        }
    }

    /// Something that must act on what the run read the first time, which a later try reads anew.
    fn refuse_changed(&mut self, step: Option<&str>, field: &str, what: &str, given: bool) {
        let source = if given {
            GIVEN
        } else {
            "a step that has \"neverStore\""
        };
        let line = format!(
            "{what} reads {source}. That step runs again when the run goes on, or is gone, and by then it may say something else. Read what you need from a step that stores its output."
        );
        let problem = refused(self.id, field, &line).in_step(step, self.wf);
        self.problems.push(problem);
    }

    fn decides(&mut self, step: Option<&str>, field: &str, what: &str, text: Option<&String>) {
        if text_reads(text, &|root| self.is(root, &self.lasting)) {
            self.refuse(step, field, what);
        }
    }

    fn step(&mut self, step: &Step, in_block: bool) {
        let name = Some(step.name.as_str());
        let at = |field: &str| format!("the \"{field}\" of step \"{}\"", step.name);
        self.decides(name, "if", &at("if"), step.condition.as_ref());
        self.decides(name, "each", &at("each"), step.each.as_ref());
        let of_items = step.each.as_ref();
        let of_items = of_items.is_some_and(|each| self.reads_held(&json!(each)));
        let outer = std::mem::replace(&mut self.item, of_items);
        let calls = self.project.workflows.contains_key(step.node.as_str());
        if calls {
            self.call(step);
        }
        if calls && step_reads(step, &|root| self.is(root, &self.lasting)) {
            let what = format!("step \"{}\", which runs a workflow,", step.name);
            self.refuse(name, "inputs", &what);
        }
        let lasts = in_block || self.project.lasts(step);
        if self.marked || self.project.holds(step) {
            self.held.insert(step.name.clone());
            let caught = step.catch.iter().map(|catch| catch.name.clone());
            self.errors.extend(caught);
            if lasts {
                self.lasting.insert(step.name.clone());
            }
        }
        // One that only reads cannot run again either on an input that is gone.
        if !lasts && step_reads(step, &|root| self.is(root, &self.lasting)) {
            self.lasting.insert(step.name.clone());
        }
        self.decides(name, "until", &at("until"), step.until.as_ref());
        self.prev = Some(step.name.clone());
        if let Some(undo) = &step.undo {
            let texts = serde_json::to_value(undo).unwrap_or_default();
            let says = says_text(&self.errors, &texts.to_string());
            if says || self.reads_held(&texts) {
                let given = self.reads_given(&texts);
                self.refuse_changed(name, "undo", &at("undo"), given);
            }
        }
        for list in [&step.on_error, &step.undo].into_iter().flatten() {
            self.entries(list, in_block);
        }
        self.item = outer;
        self.prev = Some(step.name.clone());
    }

    fn tags(&mut self) {
        for (name, template) in &self.wf.tags {
            let reads = roots(template).any(|root| self.held.contains(root))
                || says_error(&self.errors, template);
            if !self.wf.never_store && reads {
                let line = format!(
                    "tags.{name} is stored in clear, and it reads a step that has \"neverStore\". Tag the run with something else."
                );
                let field = format!("tags.{name}");
                self.problems.push(refused(self.id, &field, &line));
            }
        }
    }
}

/// What `neverStore` in the workflow `id` does not reach, and what a crash does to its run.
pub(crate) fn findings(
    id: &str,
    wf: &Workflow,
    workflows: &[(String, Workflow)],
    effects: &dyn Fn(&str) -> Option<Vec<String>>,
) -> Vec<Finding> {
    let calls = |step: &Step| {
        let mut all = workflows.iter();
        all.any(|(id, called)| *id == step.node && called.never_store)
    };
    if !holds_back(wf) && !any_step(&wf.steps, &mut |step| calls(step)) {
        return Vec::new();
    }
    let project = Project::new(workflows, effects);
    let mut copies = Copies {
        id,
        project: &project,
        whole: wf.never_store,
        // A run that changes nothing outside keeps no row, so its request is stored nowhere.
        keeps_request: any_step(&wf.steps, &mut |step| project.lasts(step)),
        held: BTreeSet::new(),
        errors: BTreeSet::new(),
        prev: false,
        found: Vec::new(),
    };
    copies.entries(&wf.steps);
    let mut found = copies.found;
    let acts = commits(&wf.steps, &project);
    if wf.never_store && acts > 1 {
        found.push(Finding {
            workflow: id.to_owned(),
            rule: RULE_NOT_RESUMED,
            path: "neverStore".to_owned(),
            message: format!(
                "a run may leave {acts} things behind one after the other, and one a crash cuts short is not resumed: it ends failed with \"input_not_kept\", half done. Put them in one \"transaction\" block, or \"neverStore\" on the steps that hold the content only"
            ),
            step: None,
        });
    }
    found
}

/// How many times one run may leave something behind: a `transaction` block does so once.
fn commits(entries: &[Entry], project: &Project<'_>) -> usize {
    let one = |entry: &Entry| match entry {
        Entry::Step(step) => usize::from(project.lasts(step)),
        Entry::Transaction(_) => 1,
        Entry::Parallel { parallel } => commits(parallel, project),
        Entry::Conditions { .. } => {
            let each = inner(entry).into_iter().map(|list| commits(list, project));
            each.max().unwrap_or(0)
        }
        Entry::Wait(_) | Entry::Fail(_) => 0,
    };
    entries.iter().map(one).sum()
}

/// Whether the step reads the part of a request that holds content; its address holds a reference.
fn reads_sent(step: &Step) -> bool {
    let inputs = serde_json::to_string(&step.inputs).unwrap_or_default();
    ["}", ".body", ".raw", ".headers", ".cookies"]
        .iter()
        .any(|part| inputs.contains(&format!("${{request{part}")))
}

struct Copies<'a> {
    id: &'a str,
    project: &'a Project<'a>,
    /// The workflow itself has `neverStore`.
    whole: bool,
    keeps_request: bool,
    held: BTreeSet<String>,
    /// The names under which entries read the error of a step whose text is not stored.
    errors: BTreeSet<String>,
    prev: bool,
    found: Vec<Finding>,
}

impl Copies<'_> {
    fn reads(&self, root: &str) -> bool {
        let content = !["auth", "env"].contains(&root);
        (self.whole && content) || self.held.contains(root) || (root == "prev" && self.prev)
    }

    /// Whether `text` holds the words of such an error; its code and node are stored as ever.
    fn says_error(&self, text: &str) -> bool {
        says_error(&self.errors, text)
    }

    fn tell(&mut self, step: Option<&str>, path: String, message: &str) {
        self.found.push(Finding {
            workflow: self.id.to_owned(),
            rule: RULE_STORED_COPY,
            path,
            message: message.to_owned(),
            step: step.map(str::to_owned),
        });
    }

    fn entries(&mut self, entries: &[Entry]) {
        for entry in entries {
            match entry {
                Entry::Step(step) if step.off => continue,
                Entry::Step(step) => self.step(step),
                Entry::Fail(fail) if !self.whole => {
                    let message = fail.message.as_ref();
                    if text_reads(message, &|root| self.reads(root))
                        || message.is_some_and(|text| self.says_error(text))
                    {
                        let path = format!("fail \"{}\"", fail.fail);
                        self.tell(None, path, "its message holds what a step with \"neverStore\" returned, and the run's error is stored");
                    }
                }
                _ => {}
            }
            let private =
                matches!(entry, Entry::Step(step) if self.whole || self.project.holds(step));
            let outer = private && self.errors.insert("error".to_owned());
            for list in inner(entry) {
                self.entries(list);
            }
            if outer {
                self.errors.remove("error");
            }
        }
    }

    fn step(&mut self, step: &Step) {
        let name = Some(step.name.as_str());
        let path = || format!("step \"{}\"", step.name);
        let holds = self.whole || self.project.holds(step);
        let inputs = serde_json::to_string(&step.inputs).unwrap_or_default();
        let reads = step_reads(step, &|root| self.reads(root))
            || self.says_error(&inputs)
            || text_reads(step.each.as_ref(), &|root| self.reads(root));
        if reads && KEEPERS.contains(&step.node.as_str()) {
            let message = format!(
                "gives {} content that is not to be stored, and that node keeps what it gets in a table of BLOK. Pass a reference",
                step.node
            );
            self.tell(name, path(), &message);
        } else if reads && !holds {
            self.tell(name, path(), "reads a step with \"neverStore\" and stores what it returns, which may be a copy. Give it \"neverStore\" too");
        }
        let called = self.project.workflows.get(step.node.as_str());
        let child = called.is_some_and(|wf| wf.never_store);
        let sent = !self.whole && self.keeps_request && reads_sent(step);
        if child && sent {
            let message = format!(
                "gives {}, which has \"neverStore\", what the request holds, and the run stores its request: the content is kept here all the same. Put \"neverStore\" on this workflow too, or, when that is only a reference to the content, accept this",
                step.node
            );
            self.tell(name, path(), &message);
        } else if step.never_store && sent {
            self.tell(name, path(), "has \"neverStore\" and reads what the request holds, which the run stores. Put \"neverStore\" on the workflow, or, when that is only a reference to the content, accept this");
        }
        self.prev = holds;
        if holds {
            self.held.insert(step.name.clone());
            self.errors
                .extend(step.catch.iter().map(|catch| catch.name.clone()));
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::needless_pass_by_value)]
mod tests {
    use super::*;
    use crate::contract::NodeContract;

    fn contracts() -> BTreeMap<String, NodeContract> {
        let node = |id: &str, effects: Value| {
            let any = json!({ "type": "object" });
            let raw = json!({ "id": id, "input": any, "output": any, "effects": effects });
            (id.to_owned(), serde_json::from_value(raw).unwrap())
        };
        [
            node("test/read@1", json!(["db.read"])),
            node("test/save@1", json!(["db"])),
            node("test/send@1", json!(["email"])),
            node("queue/enqueue@1", json!(["db"])),
            node(START, json!(["run"])),
        ]
        .into()
    }

    fn set(workflows: &[(&str, Value)]) -> Vec<(String, Workflow)> {
        let one = |(id, raw): &(&str, Value)| {
            let mut raw = raw.clone();
            raw["name"] = json!(id);
            ((*id).to_owned(), serde_json::from_value(raw).unwrap())
        };
        workflows.iter().map(one).collect()
    }

    fn lines(workflows: &[(&str, Value)]) -> Vec<String> {
        let set = set(workflows);
        let contracts = contracts();
        let mut problems = Vec::new();
        check(
            &set,
            &|id| contracts.get(id).map(NodeShape::from),
            &mut problems,
        );
        problems.iter().map(ToString::to_string).collect()
    }

    fn warned(raw: Value) -> Vec<(&'static str, Option<String>)> {
        let set = set(&[("workflows/a@1", raw)]);
        let found = crate::verify::verify_workflows(&set, &contracts());
        let ours = [RULE_STORED_COPY, RULE_NOT_RESUMED];
        let ours = found.into_iter().filter(|f| ours.contains(&f.rule));
        ours.map(|f| (f.rule, f.step)).collect()
    }

    fn step(name: &str, node: &str, more: Value) -> Value {
        let mut step = json!({ "name": name, "node": node });
        for (key, value) in more.as_object().unwrap() {
            step[key] = value.clone();
        }
        step
    }

    #[test]
    fn a_marker_says_the_size_and_nothing_else() {
        let value = json!({ "text": "é", "n": [1, 2] });
        let marker = never_stored(&value);
        assert_eq!(marker[NEVER_STORED]["bytes"], value.to_string().len());
        assert!(is_never_stored(&marker) && is_never_stored(&json!([1, marker])));
        assert!(!is_never_stored(&value) && !is_never_stored(&json!([])));
    }

    #[test]
    fn what_needs_a_resumed_run_is_refused_with_neverstore_on_the_workflow() {
        let save = || step("s", "test/save@1", json!({}));
        let found = |more: Value| {
            let mut wf = json!({ "neverStore": true, "steps": [save()] });
            for (key, value) in more.as_object().unwrap() {
                wf[key] = value.clone();
            }
            lines(&[("workflows/a@1", wf)])
        };
        assert_eq!(found(json!({})), Vec::<String>::new());
        let refused = [
            json!({ "steps": [save(), { "wait": { "for": "1s" } }] }),
            json!({ "steps": [step("s", "test/save@1", json!({ "undo": [step("u", "test/save@1", json!({}))] }))] }),
            json!({ "steps": [step("s", START, json!({ "inputs": { "workflow": "x" } }))] }),
            json!({ "trigger": { "queue": { "name": "q" } } }),
            json!({ "trigger": { "stream": { "name": "s", "group": "g" } } }),
            json!({ "trigger": { "release": {} } }),
            json!({ "tags": { "who": "${request.body.who}" } }),
            json!({ "tags": { "who": "${s.id}" } }),
        ];
        for more in refused {
            assert_eq!(
                found(more.clone()).len(),
                1,
                "{more}: {:?}",
                found(more.clone())
            );
        }
        let by_caller = found(json!({ "tags": { "who": "${auth.subject}" } }));
        assert_eq!(by_caller, Vec::<String>::new());
        let calls = json!({ "neverStore": true, "steps": [step("c", "workflows/b@1", json!({}))] });
        let waits = json!({ "steps": [{ "wait": { "for": "1s" } }] });
        let found = lines(&[("workflows/a@1", calls), ("workflows/b@1", waits)]);
        assert!(
            found.len() == 1 && found[0].contains("in workflows/b@1"),
            "{found:?}"
        );
    }

    #[test]
    fn nothing_decides_by_the_lost_output_of_a_step_that_acted() {
        let found = |node: &str, then: Value| {
            let held = step("h", node, json!({ "neverStore": true }));
            lines(&[("workflows/a@1", json!({ "steps": [held, then] }))]).len()
        };
        let reads = |field: &str| step("t", "test/save@1", json!({ field: "${h.x} == 1" }));
        for then in [
            reads("if"),
            reads("each"),
            json!({ "fail": "no", "if": "${prev.x} == null" }),
            json!({ "conditions": [{ "if": "${h.x} == 1", "steps": [] }] }),
            step(
                "t",
                "test/save@1",
                json!({ "undo": [step("u", "test/save@1", json!({ "inputs": { "x": "${h.x}" } }))] }),
            ),
        ] {
            assert_eq!(found("test/save@1", then.clone()), 1, "{then}");
            // One that only reads runs again, and may say something else by then: the run keeps the
            // way it went at an `if` or an `each`, but an `undo` has only what is read again.
            let undoes = usize::from(!then["undo"].is_null());
            assert_eq!(found("test/read@1", then.clone()), undoes, "{then}");
        }
        let waits = json!({ "wait": { "event": "paid-${h.x}" } });
        assert_eq!(found("test/read@1", waits), 1);
        assert_eq!(
            found(
                "test/save@1",
                step("t", "test/save@1", json!({ "inputs": { "x": "${h.x}" } }))
            ),
            0
        );
        for (text, found) in [("${no.message}", 1), ("${no.code}", 0)] {
            let taken = json!({ "neverStore": true, "catch": { "as": "no" } });
            let tag = json!({ "tags": { "x": text }, "steps": [step("h", "test/read@1", taken)] });
            assert_eq!(lines(&[("workflows/a@1", tag)]).len(), found, "{text}");
        }
        let tag = json!({ "tags": { "x": "${h.x}" }, "steps": [step("h", "test/read@1", json!({ "neverStore": true }))] });
        assert_eq!(lines(&[("workflows/a@1", tag)]).len(), 1);
    }

    #[test]
    fn an_undo_in_a_called_workflow_reads_nothing_its_caller_did_not_store() {
        let held = || step("h", "test/read@1", json!({ "neverStore": true }));
        let found = |given: Value, reads: &str| {
            let undo = step("u", "test/save@1", json!({ "inputs": { "x": reads } }));
            let calls = step("c", "workflows/b@1", given);
            // Two calls deep, and under another name there.
            let on = step(
                "d",
                "workflows/c@1",
                json!({ "inputs": { "own": "${request.body.id}" } }),
            );
            let acts = step("s", "test/save@1", json!({ "undo": [undo] }));
            lines(&[
                ("workflows/a@1", json!({ "steps": [held(), calls] })),
                ("workflows/b@1", json!({ "steps": [on] })),
                ("workflows/c@1", json!({ "steps": [acts] })),
            ])
        };
        let given = |text: &str| json!({ "inputs": { "id": text, "to": "x" } });
        for reads in [
            "${request.body.own}",
            "${request.body['own']}",
            "all: ${request.body}",
        ] {
            let lines = found(given("${h.id}"), reads);
            assert_eq!(lines.len(), 1, "{reads}: {lines:?}");
            assert!(
                lines[0].contains("workflows/a@1") && lines[0].contains("workflows/c@1"),
                "{lines:?}"
            );
        }
        assert_eq!(
            found(given("${request.body.id}"), "${request.body.own}").len(),
            0
        );
        assert_eq!(found(given("${h.id}"), "${request.body.other}").len(), 0);
        let mut each = given("${item}");
        each["each"] = json!("${h.ids}");
        assert_eq!(found(each, "${request.body.own}").len(), 1);
        let undo = step("u", "test/save@1", json!({ "inputs": { "x": "${item}" } }));
        let of = |each: &str| {
            let acts = step(
                "s",
                "test/save@1",
                json!({ "each": each, "undo": [undo.clone()] }),
            );
            lines(&[("workflows/a@1", json!({ "steps": [held(), acts] }))]).len()
        };
        assert_eq!((of("${h.ids}"), of("${request.body.ids}")), (1, 0));
    }

    #[test]
    fn a_workflow_that_a_marked_step_calls_stores_nothing_either() {
        let read = step("own", "test/read@1", json!({}));
        let sent = step("sent", "test/send@1", json!({}));
        let given = |more: Value| step("t", "test/save@1", more);
        let undo = json!([step(
            "u",
            "test/save@1",
            json!({ "inputs": { "x": "${own.x}" } })
        )]);
        let found = |then: &Value, marked: bool, deep: bool| {
            let calls = |id: &str, marked: bool| step("c", id, json!({ "neverStore": marked }));
            let last = if deep {
                "workflows/c@1"
            } else {
                "workflows/b@1"
            };
            let mut all = vec![
                (
                    "workflows/a@1",
                    json!({ "steps": [calls("workflows/b@1", marked)] }),
                ),
                (last, json!({ "steps": [read, sent, then] })),
            ];
            if deep {
                all.push(("workflows/b@1", json!({ "steps": [calls(last, false)] })));
            }
            lines(&all)
        };
        for then in [
            json!({ "wait": { "event": "go-${own.x}" } }),
            json!({ "wait": { "for": "${own.x}" } }),
            json!({ "wait": { "until": "${own.x}" } }),
            json!({ "wait": { "event": "go", "timeout": "${own.x}" } }),
            given(json!({ "undo": undo })),
            given(json!({ "if": "${sent.ok}" })),
            given(json!({ "each": "${sent.ids}" })),
        ] {
            for deep in [false, true] {
                assert_eq!(found(&then, false, deep), Vec::<String>::new(), "{then}");
                let lines = found(&then, true, deep);
                // One that is called by a workflow in between is told of once.
                assert_eq!(lines.len(), 1, "{then}, deep: {deep}: {lines:?}");
                assert!(
                    lines[0].contains("workflows/a@1: it runs for a step with"),
                    "{lines:?}"
                );
            }
        }
        let fine = given(json!({ "if": "${own.x}", "inputs": { "x": "${sent.id}" } }));
        assert_eq!(found(&fine, true, true), Vec::<String>::new());
    }

    #[test]
    fn an_undo_or_a_wait_reads_no_text_of_an_error_that_is_not_stored() {
        let found = |marked: bool, then: Value| {
            let bad = json!({ "neverStore": marked, "catch": { "as": "no" } });
            let steps = [step("bad", "test/read@1", bad), then];
            lines(&[("workflows/a@1", json!({ "steps": steps }))]).len()
        };
        let undo = |reads: &str| {
            let given = json!({ "if": "${no} != null", "inputs": { "x": reads } });
            step(
                "t",
                "test/save@1",
                json!({ "undo": [step("u", "test/save@1", given)] }),
            )
        };
        for refused in [
            undo("${no.message}"),
            undo("it was: ${no.details.x}"),
            json!({ "wait": { "event": "go-${no.message}" } }),
            json!({ "wait": { "event": "go", "timeout": "${no.details.wait}" } }),
            json!({ "wait": { "event": "go-${no}" } }),
        ] {
            assert_eq!(found(true, refused.clone()), 1, "{refused}");
            assert_eq!(found(false, refused.clone()), 0, "{refused}");
        }
        for fine in [
            undo("${no.code}"),
            undo("${error.message}"),
            json!({ "wait": { "event": "go-${no.code}" } }),
        ] {
            assert_eq!(found(true, fine.clone()), 0, "{fine}");
        }
    }

    #[test]
    fn what_a_text_reads_is_gone_only_where_it_is() {
        let mut scope = Scope::new();
        let told = json!({ "code": "no", "message": NEVER_STORED_TEXT, "details": null });
        scope.set("bad", caught_again(told.clone()));
        scope.set("all", json!([caught_again(told)]));
        scope.set("r", read_no_more("changed since"));
        scope.set(
            "request",
            json!({ "ip": "::1", "body": never_stored(&json!(1)) }),
        );
        let gone =
            |text: &str, whole: bool| first_gone(&json!({ "a": [text] }), &scope, whole).is_some();
        for text in [
            "${r}",
            "x ${r.a.0}",
            "${request.body.x}",
            "${bad.message}",
            "${bad.details.x}",
            "${all.0.message}",
        ] {
            assert!(gone(text, true) && gone(text, false), "{text}");
        }
        for text in [
            "${bad.code}",
            "${request.ip}",
            "${all.0.code}",
            "${none.x}",
            "$${r}",
            "r",
        ] {
            assert!(!gone(text, true) && !gone(text, false), "{text}");
        }
        for text in ["${bad}", "${all}", "${request}"] {
            assert!(gone(text, true), "{text}");
        }
        assert!(!gone("${bad} != null", false));
    }

    #[test]
    fn nobody_may_take_a_lost_value_as_data() {
        let named = |code: &str| {
            let caught = json!({ "catch": { "as": "no", "codes": [code] } });
            lines(&[(
                "workflows/a@1",
                json!({ "steps": [step("h", "test/read@1", json!({ "neverStore": true })), step("s", "test/save@1", caught)] }),
            )])
        };
        assert_eq!(named("away"), Vec::<String>::new());
        let found = named(CODE_OUTPUT_NOT_KEPT);
        assert!(
            found.len() == 1 && found[0].contains("no \"catch\" takes"),
            "{found:?}"
        );
        let again = json!({ "trigger": { "http": { "method": "POST", "path": "/a", "auth": { "mode": "public" },
            "idempotency": { "retryOn": [CODE_OUTPUT_NOT_KEPT] } } },
            "steps": [step("h", "test/read@1", json!({ "neverStore": true }))], "result": 1 });
        let found = lines(&[("workflows/a@1", again)]);
        assert!(
            found.len() == 1 && found[0].contains("retryOn"),
            "{found:?}"
        );
    }

    #[test]
    fn a_copy_and_a_run_a_crash_halves_are_warned_about() {
        let held = |more: Value| {
            let mut one = step("h", "test/read@1", more);
            one["neverStore"] = json!(true);
            one
        };
        let gives =
            |name: &str, node: &str| step(name, node, json!({ "inputs": { "x": "${h.x}" } }));
        let copy = json!({ "steps": [held(json!({})), gives("t", "test/save@1")] });
        assert_eq!(warned(copy), [(RULE_STORED_COPY, Some("t".to_owned()))]);
        let mut both = gives("t", "test/save@1");
        both["neverStore"] = json!(true);
        assert_eq!(warned(json!({ "steps": [held(json!({})), both] })), []);
        let request = held(json!({ "inputs": { "x": "${request.body.x}" } }));
        let kept = json!({ "steps": [request.clone(), step("t", "test/save@1", json!({}))] });
        assert_eq!(warned(kept), [(RULE_STORED_COPY, Some("h".to_owned()))]);
        assert_eq!(warned(json!({ "steps": [request] })), []);
        let queue = step(
            "q",
            "queue/enqueue@1",
            json!({ "inputs": { "payload": "${request.body}" } }),
        );
        let whole = json!({ "neverStore": true, "steps": [queue] });
        assert_eq!(warned(whole), [(RULE_STORED_COPY, Some("q".to_owned()))]);
        let told =
            |text: &str| json!([step("t", "test/save@1", json!({ "inputs": { "x": text } }))]);
        for (text, found) in [("${error.message}", 1), ("${error.code}", 0)] {
            let mut fails = step("h", "test/send@1", json!({ "neverStore": true }));
            fails["onError"] = told(text);
            assert_eq!(warned(json!({ "steps": [fails] })).len(), found, "{text}");
        }
        let child = json!({ "neverStore": true, "steps": [step("s", "test/save@1", json!({}))] });
        for (reads, found) in [("${request.body.text}", 1), ("${request.params.id}", 0)] {
            let calls = step("c", "workflows/b@1", json!({ "inputs": { "text": reads } }));
            let both = [
                ("workflows/a@1", json!({ "steps": [calls] })),
                ("workflows/b@1", child.clone()),
            ];
            let all = crate::verify::verify_workflows(&set(&both), &contracts());
            let ours = all
                .iter()
                .filter(|f| f.workflow == "workflows/a@1" && f.rule == RULE_STORED_COPY);
            assert_eq!(ours.count(), found, "{reads}: {all:?}");
        }
        let two = [
            step("a", "test/send@1", json!({})),
            step("b", "test/save@1", json!({})),
        ];
        assert_eq!(
            warned(json!({ "neverStore": true, "steps": two })),
            [(RULE_NOT_RESUMED, None)]
        );
        let block = json!([{ "transaction": "t", "steps": [step("a", "test/save@1", json!({})), step("b", "test/save@1", json!({}))] }]);
        assert_eq!(warned(json!({ "neverStore": true, "steps": block })), []);
    }

    #[test]
    fn an_answer_that_reads_such_a_step_is_not_stored_either() {
        let of = |raw: Value| {
            let wf = set(&[("workflows/a@1", raw)]).remove(0).1;
            answer_not_stored(&wf, &|id| id == "workflows/secret@1")
        };
        let held = || step("h", "test/read@1", json!({ "neverStore": true }));
        assert!(of(json!({ "steps": [held()] })));
        assert!(of(
            json!({ "steps": [held()], "result": { "a": ["${h.x}"] } })
        ));
        assert!(of(
            json!({ "steps": [held()], "result": 1, "response": { "headers": { "x": "${h.x}" } } })
        ));
        assert!(!of(json!({ "steps": [held()], "result": { "ok": true } })));
        assert!(of(
            json!({ "steps": [step("c", "workflows/secret@1", json!({}))] })
        ));
        assert!(!of(
            json!({ "steps": [step("c", "test/read@1", json!({}))] })
        ));
    }
}
