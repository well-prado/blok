//! Static workflow and project checker (`PATTERN.md` + Wave 1 Auth, Connections, and Transaction gates).

mod join;
mod optional;
mod socket;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock};

use chrono::DateTime;
use regex::Regex;
use serde_json::{Map, Value};

use crate::access::{ACCESS_STEP, access_step};
use crate::contract::{AuthMode, ConnectionRequirement, NodeContract, Verifier, step_raises};
use crate::cron::{ScheduleError, next_run, parse_schedule, parse_time_zone};
use crate::expr::{
    Condition, ConditionExpr, ConditionOp, ConditionRhs, TemplatePart, parse_condition,
    parse_template, path_text, whole_placeholder,
};
use crate::guard::{add_null, implies, proven_present, strip_null};
use crate::ids::{ErrorCode, StepName};
use crate::ir::{
    Branch, Catch, Entry, FailEntry, HttpMethod, HttpTrigger, OnTimeout, SignatureScheme, Step,
    Workflow, parse_duration_ms, parse_rfc3339_ms, tool_name,
};
use crate::problem::{At, Code, Problem, branch_list};
use crate::response::MaxAge;
use crate::schema::{
    JsonSchema, SchemaType, dig_json, json_kind_name, out_of_bounds, required_paths,
};
pub use socket::{SocketAsked, unfit_socket_connect, unfit_socket_disconnect, unfit_socket_event};

static ROUTE_PARAM_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"([:*])([A-Za-z0-9_]+)").expect("static route param regex is valid")
});

static TOOL_NAME_RE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"^[A-Za-z0-9_-]{1,64}$").expect("static tool name regex is valid")
});

/// The only effects a `transaction` block allows: a rollback undoes nothing else (ADR 0027).
const TRANSACTIONAL_EFFECTS: &[&str] = &["db", "db.read", "db.touch"];

/// The errors the host itself ends any step with, which no contract lists.
const HOST_ERRORS: [&str; 10] = [
    "invalid_input",
    "invalid_output",
    "timeout",
    "unexpected",
    "worker_lost",
    "input_too_large",
    "output_too_large",
    "rate_limited",
    "budget_exceeded",
    "ai_price_missing",
];

/// What the host fails a step with when a connection its node needs is not there: caught by name
/// like the ones above, and only on a step that has one (BLOK-739).
const MISSING_CONNECTION: &str = "missing_connection";

/// Summary shape of a node or sub-workflow consulted by the static checker.
#[derive(Debug, Clone, Default)]
pub struct NodeShape {
    pub input: Option<JsonSchema>,
    pub output: Option<JsonSchema>,
    pub errors: Vec<String>,
    /// Errors raised only when a step sets one of these inputs (the contract's `errorInputs`).
    pub error_inputs: BTreeMap<String, Vec<String>>,
    pub effects: Vec<String>,
    pub connections: BTreeMap<String, ConnectionRequirement>,
    /// One piece the node writes while it works (the contract's `writes`).
    pub writes: Option<JsonSchema>,
    /// A sub-workflow with an `undo` of its own.
    pub undoes: bool,
    /// A step of it can fail with [`MISSING_CONNECTION`]: a node with a connection, or a workflow
    /// that runs one.
    pub connects: bool,
}

impl From<&NodeContract> for NodeShape {
    fn from(contract: &NodeContract) -> Self {
        Self {
            input: Some(contract.input.clone()),
            output: Some(contract.output.clone()),
            errors: contract.all_error_codes(),
            error_inputs: contract.error_inputs.clone(),
            effects: contract.effects.clone(),
            connections: contract.connections.clone(),
            writes: contract.writes.clone(),
            undoes: false,
            connects: !contract.connections.is_empty(),
        }
    }
}

/// What a checked workflow reads from its request and answers with. Shared, so a map of
/// thousands of them clones in a blink (`blokctl dev` keeps the last one across reloads).
#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowShape(Arc<ShapeParts>);

/// The fields of a [`WorkflowShape`], read through it.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapeParts {
    pub input: JsonSchema,
    pub output: Option<JsonSchema>,
    pub request: JsonSchema,
    pub errors: Vec<String>,
    /// A step of it sends its node's pieces (ADR 0071).
    pub streams: bool,
    /// A step of it, or of a workflow it runs, has an `undo`.
    pub undoes: bool,
    /// A step of it, or of a workflow it runs, has a connection that may be missing.
    pub connects: bool,
}

impl From<ShapeParts> for WorkflowShape {
    fn from(parts: ShapeParts) -> Self {
        Self(Arc::new(parts))
    }
}

impl std::ops::Deref for WorkflowShape {
    type Target = ShapeParts;

    fn deref(&self) -> &ShapeParts {
        &self.0
    }
}

/// Output of checking a single workflow.
#[derive(Debug, Clone)]
pub struct CheckResult {
    pub problems: Vec<Problem>,
    pub returns: Option<JsonSchema>,
    pub request: JsonSchema,
    pub errors: Vec<String>,
    /// A step of it sends its node's pieces (ADR 0071).
    pub streams: bool,
}

#[derive(Debug, Clone, Copy)]
struct UseContext {
    certain: bool,
    required: bool,
}

/// The system node that returns its inputs (`blok-engine` `nodes/map.rs`).
const MAP_NODE: &str = "data/map@1";

const LOOSE: UseContext = UseContext {
    certain: false,
    required: false,
};

type Visible = BTreeMap<String, Option<JsonSchema>>;

/// Checks a single workflow against a lookup of available node/sub-workflow shapes.
pub fn check_workflow<F>(workflow: &Workflow, lookup: &F) -> CheckResult
where
    F: Fn(&str) -> Option<NodeShape>,
{
    let mut checker = WorkflowChecker::new(workflow);
    checker.run(lookup);
    checker.finish()
}

/// How many sub-workflow calls may nest in one run (ADR 0035): the engine fails a deeper call
/// with `workflow_too_deep`, and `blokctl check` refuses a chain that goes past it (BLOK-172).
pub const MAX_NESTED_WORKFLOW_CALLS: usize = 16;

/// Checks every workflow in topological order (supporting workflow-calling-workflow),
/// detecting cycles, chains of sub-workflow calls nested past `MAX_NESTED_WORKFLOW_CALLS`, and duplicate HTTP routes, queue names, or MCP tool names.
pub fn check_workflows(
    workflows: &[(String, Workflow)],
    contracts: &BTreeMap<String, NodeContract>,
) -> (Vec<String>, BTreeMap<String, WorkflowShape>) {
    let (problems, shapes) = find_problems(workflows, contracts);
    (problems.iter().map(Problem::to_string).collect(), shapes)
}

/// [`check_workflows`], with each problem's code and address.
pub fn find_problems(
    workflows: &[(String, Workflow)],
    contracts: &BTreeMap<String, NodeContract>,
) -> (Vec<Problem>, BTreeMap<String, WorkflowShape>) {
    let node = |id: &str| contracts.get(id).map(NodeShape::from);
    let all = (0..workflows.len()).collect();
    let (mut problems, shapes) = check_in_order(workflows, all, BTreeMap::new(), &node);
    check_nesting(workflows, &mut problems);
    check_duplicate_triggers(workflows, &mut problems);
    wildcard_clashes(workflows, &mut problems);
    crate::http_lines::check_targets(workflows, &shapes, &mut problems);
    crate::http_refused::check_targets(workflows, &mut problems);
    crate::http_live::check_reads(workflows, &node, &mut problems);
    crate::http_stream::check_waits(workflows, &mut problems);
    crate::never_store::check(workflows, &node, &mut problems);
    check_called_requests(workflows, &shapes, &mut problems);
    (problems, shapes)
}

/// What [`recheck_workflows`] found: the problems, every workflow's shape, and the workflows it
/// checked again.
#[derive(Debug, Default)]
pub struct Recheck {
    pub problems: Vec<Problem>,
    pub shapes: BTreeMap<String, WorkflowShape>,
    pub rechecked: BTreeSet<String>,
}

/// After `changed` workflows were edited, added or removed, checks again only those still in
/// `workflows` and every workflow that calls one of them, directly or through others; the
/// others keep their shape from `previous`, the result of checking the workflows before the
/// edit. Routes, queues and tools are checked across all of them, as [`check_workflows`] does.
/// `previous` must come from a check that found no problem.
pub fn recheck_workflows(
    workflows: &[(String, Workflow)],
    node: &dyn Fn(&str) -> Option<NodeShape>,
    changed: &BTreeSet<String>,
    previous: &BTreeMap<String, WorkflowShape>,
) -> Recheck {
    let rechecked = with_callers(workflows, changed);
    let done = workflows
        .iter()
        .filter(|(id, _)| !rechecked.contains(id))
        .filter_map(|(id, _)| Some((id.clone(), previous.get(id)?.clone())))
        .collect();
    let todo = (0..workflows.len())
        .filter(|&i| rechecked.contains(&workflows[i].0))
        .collect();
    let (mut problems, shapes) = check_in_order(workflows, todo, done, node);
    check_nesting(workflows, &mut problems);
    check_duplicate_triggers(workflows, &mut problems);
    wildcard_clashes(workflows, &mut problems);
    crate::http_lines::check_targets(workflows, &shapes, &mut problems);
    crate::http_refused::check_targets(workflows, &mut problems);
    crate::http_live::check_reads(workflows, node, &mut problems);
    crate::http_stream::check_waits(workflows, &mut problems);
    crate::never_store::check(workflows, node, &mut problems);
    check_called_requests(workflows, &shapes, &mut problems);
    Recheck {
        problems,
        shapes,
        rechecked,
    }
}

/// A called workflow gets its step's inputs as `request.body` and the caller's address: one that
/// needs anything else of a request would fail every run of its caller (BLOK-278).
fn check_called_requests(
    workflows: &[(String, Workflow)],
    shapes: &BTreeMap<String, WorkflowShape>,
    problems: &mut Vec<Problem>,
) {
    let calls: BTreeMap<&str, BTreeSet<String>> = workflows
        .iter()
        .map(|(id, wf)| {
            (
                id.as_str(),
                referenced_units(&wf.steps).into_iter().collect(),
            )
        })
        .collect();
    let needs = |id: &str| {
        let required = shapes.get(id).and_then(|s| s.request.required.as_deref());
        required.unwrap_or_default()
    };
    for (id, wf) in workflows {
        for callee in &calls[id.as_str()] {
            for part in needs(callee).iter().filter(|p| *p != "body" && *p != "ip") {
                let line = format!(
                    "{id}: \"{callee}\" reads ${{request.{part}}}, which a workflow called as a step does not get. Pass it in the step's \"inputs\" and read it from ${{request.body}}."
                );
                problems.push(
                    Problem::in_field(Code::RequestNotGiven, id, "steps", line).at_call(wf, callee),
                );
            }
        }
        if wf.trigger.as_ref().is_none_or(only_http) {
            continue;
        }
        let mut todo: Vec<&String> = calls[id.as_str()].iter().collect();
        let mut seen = BTreeSet::new();
        while let Some(callee) = todo.pop() {
            if !seen.insert(callee) {
                continue;
            }
            if needs(callee).iter().any(|part| part == "ip") {
                let line = format!(
                    "{id}: \"{callee}\" reads ${{request.ip}}, and only an http route has a caller's address to hand it."
                );
                problems.push(
                    Problem::in_field(Code::RequestNotGiven, id, "steps", line).at_call(wf, callee),
                );
            }
            todo.extend(calls.get(callee.as_str()).into_iter().flatten());
        }
    }
}

/// What each trigger hands the workflow: an MCP call also brings its HTTP request's headers.
fn given_by(trigger: &crate::ir::Trigger) -> [(&'static str, bool, &'static [&'static str]); 7] {
    let body_only: &'static [&'static str] = &["body"];
    [
        (
            "a schedule, which hands it a body and params (scheduledAtMs, timezone)",
            trigger.cron.is_some(),
            &["body", "params"],
        ),
        (
            "a queue message, which hands it a body and nothing else",
            trigger.queue.is_some(),
            body_only,
        ),
        (
            "a stream record, which hands it a body and params (stream, group, partition, offset, key)",
            trigger.stream.is_some(),
            &["body", "params"],
        ),
        (
            "a channel, which hands it a body and nothing else",
            trigger.channel.is_some(),
            body_only,
        ),
        (
            "a run that failed, which hands it a body and nothing else",
            trigger.runs.is_some(),
            body_only,
        ),
        (
            "a new version of the app, which hands it a body and nothing else",
            trigger.release.is_some(),
            body_only,
        ),
        (
            "an agent calling it as a tool, which hands it a body and the request's headers and cookies",
            trigger.mcp.is_some(),
            &["body", "headers", "cookies", "method"],
        ),
    ]
}

/// Whether every run this trigger starts has a caller's address.
fn only_http(trigger: &crate::ir::Trigger) -> bool {
    trigger.mcp.is_none()
        && trigger.cron.is_none()
        && trigger.queue.is_none()
        && trigger.stream.is_none()
        && trigger.channel.is_none()
        && trigger.runs.is_none()
        && trigger.release.is_none()
}

/// The ids in `changed` that are workflows, and every workflow that calls one, transitively.
fn with_callers(workflows: &[(String, Workflow)], changed: &BTreeSet<String>) -> BTreeSet<String> {
    let mut callers: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for (id, wf) in workflows {
        for unit in referenced_units(&wf.steps) {
            callers.entry(unit).or_default().push(id);
        }
    }
    let mut found: BTreeSet<String> = workflows
        .iter()
        .filter(|(id, _)| changed.contains(id))
        .flat_map(|(id, wf)| {
            [
                Some(id),
                crate::http_lines::taker_of(wf),
                crate::http_refused::hears(wf),
            ]
        })
        .flatten()
        .cloned()
        .collect();
    let mut todo: Vec<&str> = changed.iter().map(String::as_str).collect();
    while let Some(id) = todo.pop() {
        for caller in callers.get(id).into_iter().flatten() {
            if found.insert((*caller).to_owned()) {
                todo.push(caller);
            }
        }
    }
    found
}

/// Checks the workflows at `todo` once every workflow they call is in `done`, adding each one's
/// shape there; the ones left call each other in a circle.
fn check_in_order(
    workflows: &[(String, Workflow)],
    mut remaining: Vec<usize>,
    mut done: BTreeMap<String, WorkflowShape>,
    node: &dyn Fn(&str) -> Option<NodeShape>,
) -> (Vec<Problem>, BTreeMap<String, WorkflowShape>) {
    let own: BTreeSet<&str> = workflows.iter().map(|(id, _)| id.as_str()).collect();
    let mut problems = Vec::new();
    while !remaining.is_empty() {
        let (ready, waiting): (Vec<usize>, Vec<usize>) = remaining.iter().partition(|&&idx| {
            referenced_units(&workflows[idx].1.steps)
                .iter()
                .all(|dep| !own.contains(dep.as_str()) || done.contains_key(dep))
        });
        if ready.is_empty() {
            let names: Vec<&str> = waiting.iter().map(|&i| workflows[i].0.as_str()).collect();
            let line = format!(
                "These workflows call each other in a circle: {}.",
                names.join(", ")
            );
            problems.push(Problem::in_field(
                Code::CallsInCircle,
                names[0],
                "steps",
                line,
            ));
            break;
        }
        for idx in ready {
            let (id, wf) = &workflows[idx];
            let mut checker = WorkflowChecker::new(wf);
            (checker.given_auth, checker.given_by) = crate::http_lines::caller_of(workflows, id);
            checker.run(&|target: &str| match done.get(target) {
                Some(shape) => Some(NodeShape {
                    input: Some(shape.input.clone()),
                    output: shape.output.clone(),
                    errors: shape.errors.clone(),
                    error_inputs: BTreeMap::new(),
                    effects: Vec::new(),
                    connections: BTreeMap::new(),
                    writes: shape.streams.then(JsonSchema::any),
                    undoes: shape.undoes,
                    connects: shape.connects,
                }),
                None => node(target),
            });
            let result = checker.finish();
            let found = result.problems.iter().cloned();
            problems.extend(found.map(|problem| problem.of_workflow(id)));
            let units = referenced_units(&wf.steps);
            let undoes = has_undo(&wf.steps)
                || units
                    .iter()
                    .any(|unit| done.get(unit).is_some_and(|shape| shape.undoes));
            let connects = units.iter().any(|unit| match done.get(unit) {
                Some(shape) => shape.connects,
                None => node(unit).is_some_and(|found| found.connects),
            });
            let input = wf.input.as_deref();
            done.insert(id.clone(), shape_of(result, undoes, connects, input));
        }
        remaining = waiting;
    }
    (problems, done)
}

/// Names each workflow whose chain is the first to go one sub-workflow call past
/// [`MAX_NESTED_WORKFLOW_CALLS`]: every longer chain holds such a workflow, so each is reported
/// once. Workflows in a circle are left to [`check_in_order`].
fn check_nesting(workflows: &[(String, Workflow)], problems: &mut Vec<Problem>) {
    let calls: BTreeMap<&str, Vec<String>> = workflows
        .iter()
        .map(|(id, wf)| (id.as_str(), referenced_units(&wf.steps)))
        .collect();
    let mut nesting: BTreeMap<&str, usize> = BTreeMap::new();
    let mut remaining: Vec<&str> = calls.keys().copied().collect();
    loop {
        let (ready, waiting): (Vec<&str>, Vec<&str>) = remaining.iter().partition(|id| {
            calls[*id]
                .iter()
                .all(|dep| !calls.contains_key(dep.as_str()) || nesting.contains_key(dep.as_str()))
        });
        if ready.is_empty() {
            break;
        }
        for id in ready {
            let deepest = calls[id]
                .iter()
                .filter_map(|dep| nesting.get(dep.as_str()))
                .max()
                .map_or(0, |calls| calls + 1);
            nesting.insert(id, deepest);
            if deepest == MAX_NESTED_WORKFLOW_CALLS + 1 {
                let line = format!(
                    "{id}: its steps start a chain of {deepest} nested sub-workflow calls; at most {MAX_NESTED_WORKFLOW_CALLS} nest (a deeper run fails with workflow_too_deep). Flatten the chain."
                );
                problems.push(Problem::in_field(Code::CallsTooDeep, id, "steps", line));
            }
        }
        remaining = waiting;
    }
}

/// Whether running `entries` to their end always meets a `fail` of their own.
fn always_fails(entries: &[Entry]) -> bool {
    entries.iter().any(|entry| match entry {
        Entry::Fail(fail) => fail.condition.is_none(),
        Entry::Transaction(tx) => always_fails(&tx.steps),
        Entry::Conditions { conditions } => {
            conditions.iter().any(|b| matches!(b, Branch::Else { .. }))
                && conditions.iter().all(|branch| match branch {
                    Branch::If { steps, .. } | Branch::Else { steps } => always_fails(steps),
                })
        }
        Entry::Step(_) | Entry::Wait(_) | Entry::Parallel { .. } => false,
    })
}

/// Whether a step among the entries has an `undo`.
fn has_undo(entries: &[Entry]) -> bool {
    entries.iter().any(|entry| match entry {
        Entry::Step(step) => step.undo.is_some() || step.on_error.as_deref().is_some_and(has_undo),
        Entry::Conditions { conditions } => conditions.iter().any(|branch| {
            let (Branch::If { steps, .. } | Branch::Else { steps }) = branch;
            has_undo(steps)
        }),
        Entry::Parallel { parallel } => has_undo(parallel),
        Entry::Transaction(tx) => has_undo(&tx.steps),
        Entry::Fail(_) | Entry::Wait(_) => false,
    })
}

/// `declared`: the workflow's own `input`, which what runs it is held to.
fn shape_of(
    result: CheckResult,
    undoes: bool,
    connects: bool,
    declared: Option<&JsonSchema>,
) -> WorkflowShape {
    let read = result
        .request
        .properties
        .as_ref()
        .and_then(|p| p.get("body"))
        .cloned();
    let body_input = declared
        .cloned()
        .or(read)
        .unwrap_or_else(|| JsonSchema::object(BTreeMap::new(), Vec::new()));
    WorkflowShape::from(ShapeParts {
        input: body_input,
        output: result.returns,
        request: result.request,
        errors: result.errors,
        streams: result.streams,
        undoes,
        connects,
    })
}

/// The names of a path's `:name` segments and of its `*name` at the end.
pub fn route_params(path: &str) -> BTreeSet<&str> {
    ROUTE_PARAM_RE
        .captures_iter(path)
        .filter_map(|c| c.get(2).map(|m| m.as_str()))
        .collect()
}

/// An alias names every parameter of the trigger's own path: the steps read them by those names,
/// whichever route the request came in by.
fn alias_problems(http: &HttpTrigger) -> Vec<String> {
    let own = route_params(&http.path);
    let mut problems = Vec::new();
    for (alias, (method, path)) in http.aliases.iter().zip(http.routes().skip(1)) {
        if alias.method.is_none() && alias.path.is_none() {
            problems.push("A trigger alias is empty. Give it a path, a method or both.".to_owned());
            continue;
        }
        if !path.starts_with('/') {
            problems.push(format!(
                "The trigger's alias path is \"{path}\". A path starts with \"/\", like \"/orders\"."
            ));
        }
        for missing in own.difference(&route_params(path)) {
            problems.push(format!(
                "The trigger's alias {} {path} has no \":{missing}\", which its own path has. Name the same parameters in every route.",
                method.as_str()
            ));
        }
    }
    problems
}

/// A wildcard (`*name`) is the whole last segment of a path, and takes the rest of an address.
fn wildcard_problem(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.trim_end_matches('/').split('/').collect();
    let (last, before) = parts.split_last()?;
    let misplaced = before.iter().any(|part| part.contains('*'))
        || (last.contains('*') && !(last.starts_with('*') && ROUTE_PARAM_RE.is_match(last)));
    misplaced.then(|| {
        format!(
            "The trigger's path is \"{path}\". A wildcard has a name and is the whole last part, like \"/files/*name\"."
        )
    })
}

/// The path with each parameter's name left out: two paths of one shape take the same addresses.
fn path_shape(path: &str) -> String {
    ROUTE_PARAM_RE
        .replace_all(path.trim_end_matches('/'), "$1")
        .into_owned()
}

/// A wildcard and a parameter at one place (`/files/*name`, `/files/:id`): the router cannot tell
/// which of the two an address is for, so the server would not start.
fn wildcard_clashes(workflows: &[(String, Workflow)], problems: &mut Vec<Problem>) {
    let routes = || {
        workflows.iter().flat_map(|(id, wf)| {
            let http = wf.trigger.iter().filter_map(|t| t.http.as_ref());
            http.flat_map(HttpTrigger::routes)
                .map(move |(_, path)| (id, path))
        })
    };
    let wildcards: BTreeMap<String, (&String, &str)> = routes()
        .filter_map(|(id, path)| {
            let shape = path_shape(path);
            Some((shape.strip_suffix('*')?.to_owned(), (id, path)))
        })
        .collect();
    let mut told = BTreeSet::new();
    for (id, path) in routes() {
        let shape = path_shape(path);
        let clash = shape
            .match_indices("/:")
            .find_map(|(at, _)| wildcards.get(&shape[..=at]));
        if let Some((other, wildcard)) = clash
            && told.insert((id, path))
        {
            let line = format!(
                "{other} answers {wildcard} and {id} answers {path}: a wildcard and a parameter cannot share a place. Give one of them a fixed part before it."
            );
            problems.push(Problem::in_field(
                Code::AlreadyTaken,
                id,
                "trigger.http.path",
                line,
            ));
        }
    }
}

fn check_duplicate_triggers(workflows: &[(String, Workflow)], problems: &mut Vec<Problem>) {
    let mut taken: BTreeMap<String, String> = BTreeMap::new();
    let mut claim = |key: String, id: &str, field: &str, msg: String| {
        if let Some(other) = taken.get(&key) {
            problems.push(Problem::in_field(
                Code::AlreadyTaken,
                id,
                field,
                format!("{other} and {id} {msg}"),
            ));
        } else {
            taken.insert(key, id.to_owned());
        }
    };
    for (id, wf) in workflows {
        let Some(trigger) = &wf.trigger else {
            continue;
        };
        if let Some(http) = &trigger.http {
            for (method, path) in http.routes().chain(http.form_pages()) {
                let normalized = path_shape(path);
                let method = method.as_str();
                claim(
                    format!("http {method} {normalized}"),
                    id,
                    "trigger.http.path",
                    format!("both answer {method} {path}. A route belongs to one workflow."),
                );
            }
        }
        if let Some(queue) = &trigger.queue
            && !queue.name.is_empty()
        {
            claim(
                format!("queue {}", queue.name),
                id,
                "trigger.queue.name",
                format!(
                    "both read the queue \"{}\". A queue belongs to one workflow.",
                    queue.name
                ),
            );
        }
        if let Some(stream) = &trigger.stream {
            for (key, why) in stream_claims(stream) {
                claim(key, id, "trigger.stream", why);
            }
        }
        if let Some(mcp) = &trigger.mcp {
            let tool = tool_name(id, wf);
            // Each server lists its own tools (BLOK-597).
            let server = mcp.server.as_deref().unwrap_or("");
            claim(
                format!("mcp {server} {tool}"),
                id,
                "trigger.mcp.tool",
                format!(
                    "are both the tool \"{tool}\". A tool name belongs to one workflow of a server."
                ),
            );
        }
    }
}

/// What one stream trigger claims for its workflow alone: its group, and its stream's source.
fn stream_claims(stream: &crate::ir::StreamTrigger) -> Vec<(String, String)> {
    let mut claims = Vec::new();
    if !stream.name.is_empty() {
        claims.push((
            format!("stream {} {}", stream.name, stream.group),
            format!(
                "both read the stream \"{}\" as the group \"{}\". A group belongs to one workflow; give the other its own group.",
                stream.name, stream.group
            ),
        ));
    }
    if let Some(source) = &stream.source {
        claims.push((
            format!("source {}", stream.name),
            format!(
                "both give the stream \"{}\" a source ({}). One trigger names it, and the other groups read the same stream.",
                stream.name, source.node
            ),
        ));
    }
    claims
}

/// The id of every node and workflow the entries call, nested ones included.
pub fn referenced_units(entries: &[Entry]) -> Vec<String> {
    let mut out = Vec::new();
    for entry in entries {
        match entry {
            Entry::Conditions { conditions } => {
                for branch in conditions {
                    let steps = match branch {
                        Branch::If { steps, .. } | Branch::Else { steps } => steps,
                    };
                    out.extend(referenced_units(steps));
                }
            }
            Entry::Parallel { parallel } => out.extend(referenced_units(parallel)),
            Entry::Transaction(tx) => out.extend(referenced_units(&tx.steps)),
            Entry::Fail(_) | Entry::Wait(_) => {}
            Entry::Step(step) => {
                out.push(step.node.clone());
                if let Some(on_error) = &step.on_error {
                    out.extend(referenced_units(on_error));
                }
                if let Some(undo) = &step.undo {
                    out.extend(referenced_units(undo));
                }
            }
        }
    }
    out
}

struct WorkflowChecker<'a> {
    workflow: &'a Workflow,
    problems: Vec<Problem>,
    /// The JSON pointer of the entry being checked, part by part; empty outside the steps.
    place: Vec<String>,
    /// The step or wait that entry is, or is inside.
    step: Option<String>,
    request: JsonSchema,
    route: Option<&'a str>,
    route_params: BTreeSet<String>,
    names: BTreeSet<String>,
    fails: BTreeMap<String, String>,
    /// A step sends its node's pieces.
    streams: bool,
    returns: Option<JsonSchema>,
    /// Steps an `if` may skip, by name, with that `if`: only what runs under the same or a
    /// stronger condition reads one, or an `== null` / `!= null` test, or a key of an object
    /// `result` (a page's deferred prop), since a key that reads nothing is left out.
    guards: BTreeMap<String, (String, ConditionExpr)>,
    /// The conditions known to hold where the checker is: the `if` of the step it checks, the
    /// branch it is in, the earlier parts of an `&&` (BLOK-141, 145, 151).
    context: Vec<ConditionExpr>,
    /// Steps every branch of a `conditions` block makes, with outputs that have nothing in common.
    mixed: BTreeSet<String>,
    /// Steps that are turned off, whose output nothing may read.
    off: BTreeSet<String>,
    /// Set while an object `result` is checked: its keys may read a skipped step.
    skip_ok: bool,
    /// The run's `timeout`, which no step's `deadline` or wait may pass.
    run_limits: crate::RunLimitsMs,
    /// The sign-in of the route whose body this workflow takes: it has no trigger of its own.
    given_auth: AuthMode,
    /// The route that sign-in is of.
    given_by: Option<String>,
    /// What of the request may be null, as every read of it tests that first.
    optional: optional::Optional,
}

/// What is wrong with `auth.header`.
fn header_problem(header: &str, verified: bool) -> Option<String> {
    let why = if !verified {
        "carries a credential nothing checks: name the node in auth.verify"
    } else if !crate::response::is_token(header) {
        "is not a header name"
    } else if header.eq_ignore_ascii_case("cookie") {
        "is read already: the host signs a person in with it"
    } else {
        return None;
    };
    Some(format!("auth.header \"{header}\" {why}."))
}

impl<'a> WorkflowChecker<'a> {
    fn new(workflow: &'a Workflow) -> Self {
        let route = workflow
            .trigger
            .as_ref()
            .and_then(|t| t.http.as_ref())
            .map(|h| h.path.as_str());
        let route_params = route
            .map(|path| route_params(path).into_iter().map(str::to_owned).collect())
            .unwrap_or_default();
        Self {
            workflow,
            problems: Vec::new(),
            place: Vec::new(),
            step: None,
            request: JsonSchema::object(BTreeMap::new(), Vec::new()),
            route,
            route_params,
            names: BTreeSet::new(),
            mixed: BTreeSet::new(),
            off: BTreeSet::new(),
            fails: BTreeMap::new(),
            streams: false,
            returns: None,
            guards: BTreeMap::new(),
            context: Vec::new(),
            skip_ok: false,
            run_limits: crate::RunLimitsMs::default(),
            given_auth: AuthMode::Public,
            given_by: None,
            optional: optional::Optional::default(),
        }
    }

    /// A problem in the entry being checked, at the field `at` says.
    fn tell(&mut self, code: Code, at: &At, line: impl Into<String>) {
        let mut problem = Problem::of(code, line);
        problem.at = (!self.place.is_empty()).then(|| format!("/{}", self.place.join("/")));
        problem.step.clone_from(&self.step);
        problem.field = at.path();
        self.problems.push(problem);
    }

    fn tell_all(&mut self, code: Code, at: &At, lines: impl IntoIterator<Item = String>) {
        for line in lines {
            self.tell(code, at, line);
        }
    }

    fn bad_trigger(&mut self, field: &str, lines: impl IntoIterator<Item = String>) {
        self.tell_all(Code::BadTrigger, &At::field(field), lines);
    }

    /// Runs `check` with `part` as the next part of the place.
    fn inside<T>(&mut self, part: impl Into<String>, check: impl FnOnce(&mut Self) -> T) -> T {
        self.place.push(part.into());
        let out = check(self);
        self.place.pop();
        out
    }

    /// Runs `check` on the entry at `index` of the list the place is, which is or holds what
    /// `name` names.
    fn at_entry<T>(
        &mut self,
        index: usize,
        entry: &Entry,
        check: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let name = match entry {
            Entry::Step(step) => Some(&step.name),
            Entry::Wait(wait) => wait.name.as_ref(),
            _ => None,
        };
        let outer = self.step.clone();
        if name.is_some() {
            self.step = name.cloned();
        }
        let out = self.inside(index.to_string(), check);
        self.step = outer;
        out
    }

    fn run<F: Fn(&str) -> Option<NodeShape>>(&mut self, lookup: &F) {
        for (code, field, line) in crate::run_tags::check(self.workflow) {
            self.tell(code, &At::field(field), line);
        }
        if self.workflow.steps.is_empty() {
            self.tell(
                Code::NoSteps,
                &At::field("steps"),
                "It has no steps yet. Add at least one.".to_owned(),
            );
            self.check_non_http_triggers();
            return;
        }
        self.inside("steps", |c| c.collect_names(&c.workflow.steps));

        let mut visible = Visible::new();
        visible.insert("request".to_owned(), request_visible_schema(self.workflow));
        visible.insert("env".to_owned(), None);
        self.check_live_templates(&visible, lookup);
        if self.auth_mode() != AuthMode::Public {
            visible.insert("auth".to_owned(), Some(auth_principal_schema()));
        }

        self.run_limits = self.run_limits();
        let visible = self.inside("steps", |c| {
            c.walk_on(&c.workflow.steps, visible, true, true, false, lookup)
        });

        if let Some(result) = &self.workflow.result {
            self.skip_ok = result.is_object();
            self.returns =
                Some(self.check_value(result, None, &visible, &At::new("result", "result"), LOOSE));
            self.skip_ok = false;
        } else if let Some(prev) = visible.get("prev") {
            self.returns.clone_from(prev);
        } else {
            self.tell(
                Code::NoResult,
                &At::field("result"),
                "Nothing is left to answer with. Add a \"result\", or end on a single step."
                    .to_owned(),
            );
        }
        self.check_response(&visible);
        self.check_late_tags(&visible);
        self.context.clear();

        self.check_http_trigger();
        self.check_non_http_triggers();
        self.check_verify(lookup);
        self.check_form(lookup);
        self.check_stream_source(lookup);
    }

    /// The tags that read a step (BLOK-476): the fields they read exist. A step in a branch is not
    /// there for every run, and such a run goes without the tag.
    fn check_late_tags(&mut self, visible: &Visible) {
        for (name, template) in &self.workflow.tags {
            let read = crate::run_tags::steps_read(template);
            if read.is_empty() || read.iter().any(|step| !visible.contains_key(step)) {
                continue;
            }
            let place = format!("tags.{name}");
            let text = Value::String(template.clone());
            self.skip_ok = true;
            self.check_value(&text, None, visible, &At::new(&place, &place), LOOSE);
            self.skip_ok = false;
        }
    }

    /// What a live route's channels and first cursor read of the request and its access rule.
    fn check_live_templates<F: Fn(&str) -> Option<NodeShape>>(
        &mut self,
        request: &Visible,
        lookup: &F,
    ) {
        let http = self.workflow.trigger.as_ref().and_then(|t| t.http.as_ref());
        let Some(live) = http.and_then(|h| h.live.as_ref()) else {
            return;
        };
        let mut visible = request.clone();
        if self.auth_mode() != AuthMode::Public {
            visible.insert("auth".to_owned(), Some(auth_principal_schema()));
        }
        if let Some(rule) = access_step(self.workflow) {
            let output = lookup(&rule.node).and_then(|shape| shape.output);
            visible.insert(ACCESS_STEP.to_owned(), output);
        }
        for text in live.on.iter().chain(&live.cursor) {
            let text = Value::String(text.clone());
            self.check_value(
                &text,
                None,
                &visible,
                &At::new("live", "trigger.http.live"),
                LOOSE,
            );
        }
    }

    /// `stream.source` names a node made to listen, with an input it takes and its connections.
    fn check_stream_source<F: Fn(&str) -> Option<NodeShape>>(&mut self, lookup: &F) {
        let stream = self
            .workflow
            .trigger
            .as_ref()
            .and_then(|t| t.stream.as_ref());
        let Some(source) = stream.and_then(|s| s.source.as_ref()) else {
            return;
        };
        let place = At::field("trigger.stream.source");
        let node = &source.node;
        let Some(shape) = lookup(node) else {
            self.tell(
                Code::UnknownNode,
                &place.on("node"),
                format!("stream.source: \"{node}\" is not a known node."),
            );
            return;
        };
        if !shape.effects.iter().any(|e| e == crate::STREAM_SOURCE) {
            let line = format!(
                "stream.source: \"{node}\" does not listen to a broker: its contract does not declare the effect \"{}\". Use a node made for it (rabbitmq/listen@1, kafka/listen@1, mqtt/listen@1 in the catalog).",
                crate::STREAM_SOURCE
            );
            self.tell(Code::UnfitNode, &place.on("node"), line);
        }
        for (handle, req) in &shape.connections {
            if !req.optional && !source.connect.contains_key(handle) {
                let line = format!(
                    "stream.source: \"{node}\" requires connection \"{handle}\" (provider \"{}\"). Bind it with `connect` or run: blokctl connection add {}",
                    req.provider, req.provider
                );
                self.tell(Code::MissingConnection, &place.on("connect"), line);
            }
        }
        if source.inputs.to_string().contains("${") {
            let line = "stream.source: its inputs are plain values; there is no request or step to read with ${}.";
            self.tell(Code::BadExpression, &place.on("inputs"), line);
        } else if let Some(why) = misfit(
            Some(&written_shape(&source.inputs)),
            shape.input.as_ref(),
            "",
        ) {
            self.tell(
                Code::WrongType,
                &place.on("inputs"),
                format!("stream.source: the inputs do not fit \"{node}\": {why}."),
            );
        }
    }

    /// `form.from` names a node that takes the page's address and only reads.
    fn check_form<F: Fn(&str) -> Option<NodeShape>>(&mut self, lookup: &F) {
        let http = self.workflow.trigger.as_ref().and_then(|t| t.http.as_ref());
        let form = http.and_then(|h| h.form.as_ref());
        let Some(node) = form.and_then(|f| f.from.as_ref()) else {
            return;
        };
        let given = ["params", "query"].map(|k| (k.to_owned(), JsonSchema::kind("object")));
        let names = given.iter().map(|(name, _)| name.clone()).collect();
        let given = JsonSchema::object(given.into_iter().collect(), names).closed();
        let why = lookup(node).map_or_else(
            || Some("is not a known node".to_owned()),
            |shape| {
                let taken = misfit(Some(&given), shape.input.as_ref(), "").map(|why| {
                    format!("is called with {{ params, query }}, and its input does not take that: {why}")
                });
                taken.or_else(|| unfit_guard(&shape, &BTreeMap::new(), "a form's node"))
            },
        );
        if let Some(why) = why {
            self.tell(
                Code::UnfitNode,
                &At::field("trigger.http.form.from"),
                format!("form.from: \"{node}\" {why}."),
            );
        }
    }

    /// No `auth.access` is left unresolved, and `auth.verify` names a node that takes a credential, only reads, and names the caller.
    fn check_verify<F: Fn(&str) -> Option<NodeShape>>(&mut self, lookup: &F) {
        let trigger = self.workflow.trigger.as_ref();
        let policies = [
            (
                "trigger.http.auth",
                trigger.and_then(|t| t.http.as_ref()?.auth.as_ref()),
            ),
            (
                "trigger.mcp.auth",
                trigger.and_then(|t| t.mcp.as_ref()?.auth.as_ref()),
            ),
        ];
        for (field, policy) in policies {
            let Some(policy) = policy else { continue };
            let place = At::field(field);
            if let Some(rule) = &policy.access {
                let line = format!(
                    "auth.access \"{rule}\" was not resolved, so nothing would check it. Load the project with blokctl, or apply its rules first (blok_domain::apply_access)."
                );
                self.tell(Code::BadAuth, &place.on("access"), line);
            }
            if let Some(header) = &policy.header {
                self.tell_all(
                    Code::BadAuth,
                    &place.on("header"),
                    header_problem(header, policy.verify.is_some()),
                );
            }
            let Some(verifier) = &policy.verify else {
                continue;
            };
            let node = &verifier.node;
            if policy.mode == AuthMode::Public {
                let line = format!(
                    "auth.verify \"{node}\" never runs: auth.mode is public. Set it to \"required\" or \"optional\"."
                );
                self.tell(Code::BadAuth, &place.on("verify"), line);
            }
            let why = lookup(node).map_or_else(
                || Some("is not a known node".to_owned()),
                |shape| unfit_verifier(&shape, verifier),
            );
            if let Some(why) = why {
                self.tell(
                    Code::UnfitNode,
                    &place.on("verify"),
                    format!("auth.verify: \"{node}\" {why}."),
                );
            }
        }
    }

    fn auth_mode(&self) -> AuthMode {
        let http_mode = self
            .workflow
            .trigger
            .as_ref()
            .and_then(|t| t.http.as_ref())
            .and_then(|h| h.auth.as_ref())
            .map(|a| a.mode);
        let mcp_mode = self
            .workflow
            .trigger
            .as_ref()
            .and_then(|t| t.mcp.as_ref())
            .and_then(|m| m.auth.as_ref())
            .map(|a| a.mode);
        http_mode.or(mcp_mode).unwrap_or(self.given_auth)
    }

    fn collect_names(&mut self, entries: &[Entry]) {
        for (index, entry) in entries.iter().enumerate() {
            self.at_entry(index, entry, |c| c.collect_entry_names(entry));
        }
    }

    fn collect_entry_names(&mut self, entry: &Entry) {
        match entry {
            Entry::Conditions { conditions } => {
                // One branch runs, so two of them may use the same name (CORE-28).
                let before = self.names.clone();
                let mut all = before.clone();
                for (index, branch) in conditions.iter().enumerate() {
                    let (key, steps) = branch_list(branch);
                    self.names.clone_from(&before);
                    let list = format!("conditions/{index}/{key}");
                    self.inside(list, |c| c.collect_names(steps));
                    all.append(&mut self.names);
                }
                self.names = all;
            }
            Entry::Parallel { parallel } => {
                self.inside("parallel", |c| c.collect_names(parallel));
            }
            Entry::Transaction(tx) => self.inside("steps", |c| c.collect_names(&tx.steps)),
            Entry::Fail(fail) => {
                if let Err(err) = ErrorCode::parse(&fail.fail) {
                    self.tell(Code::BadName, &At::field("fail"), err.message);
                }
            }
            Entry::Wait(wait) => {
                if let Some(name) = &wait.name {
                    let twice = format!("Two steps or waits are named \"{name}\".");
                    self.take_name(name, "name", twice);
                }
            }
            Entry::Step(step) => {
                let twice = format!("Two steps are named \"{}\".", step.name);
                self.take_name(&step.name, "name", twice);
                if let Some(catch) = &step.catch {
                    let twice = format!(
                        "step \"{}\": its \"catch\" is named \"{}\", a name another step has.",
                        step.name, catch.name
                    );
                    self.take_name(&catch.name, "catch.as", twice);
                }
                for (key, list) in [("onError", &step.on_error), ("undo", &step.undo)] {
                    if let Some(list) = list {
                        self.inside(key, |c| c.collect_names(list));
                    }
                }
            }
        }
    }

    /// Keeps `name` for the entry being read; `twice` says that another has it.
    fn take_name(&mut self, name: &str, field: &str, twice: String) {
        if let Err(err) = StepName::parse(name) {
            self.tell(Code::BadName, &At::field(field), err.message);
        }
        if !self.names.insert(name.to_owned()) {
            self.tell(Code::DuplicateName, &At::field(field), twice);
        }
    }

    /// Walks a list of its own (a branch, an `onError`, an `undo`): what its `fail` entries rule
    /// out holds only inside it.
    fn walk<F: Fn(&str) -> Option<NodeShape>>(
        &mut self,
        entries: &[Entry],
        visible: Visible,
        certain: bool,
        counts: bool,
        in_tx: bool,
        lookup: &F,
    ) -> Visible {
        let depth = self.context.len();
        let end = self.walk_on(entries, visible, certain, counts, in_tx, lookup);
        self.context.truncate(depth);
        end
    }

    /// Walks entries the run goes on from: past a `fail` with an `if`, that `if` did not hold, so
    /// `{ "fail": "gone", "if": "${a.b} == null" }` proves `${a.b}` is there (BLOK-466).
    fn walk_on<F: Fn(&str) -> Option<NodeShape>>(
        &mut self,
        entries: &[Entry],
        mut visible: Visible,
        certain: bool,
        counts: bool,
        in_tx: bool,
        lookup: &F,
    ) -> Visible {
        for (index, entry) in entries.iter().enumerate() {
            self.at_entry(index, entry, |c| {
                c.walk_entry(entry, &mut visible, certain, counts, in_tx, lookup);
            });
        }
        visible
    }

    fn walk_entry<F: Fn(&str) -> Option<NodeShape>>(
        &mut self,
        entry: &Entry,
        visible: &mut Visible,
        certain: bool,
        counts: bool,
        in_tx: bool,
        lookup: &F,
    ) {
        match entry {
            Entry::Conditions { conditions } => {
                self.walk_conditions(conditions, visible, counts, in_tx, lookup);
            }
            Entry::Parallel { parallel } => self.inside("parallel", |c| {
                let before = visible.clone();
                for (index, one) in parallel.iter().enumerate() {
                    let mut end = before.clone();
                    let depth = c.context.len();
                    c.at_entry(index, one, |c| {
                        c.walk_entry(one, &mut end, certain, counts, in_tx, lookup);
                    });
                    c.context.truncate(depth);
                    for (name, shape) in end {
                        if !before.contains_key(&name) && name != "prev" {
                            visible.insert(name, shape);
                        }
                    }
                }
                visible.remove("prev");
            }),
            Entry::Transaction(tx) => {
                let before = std::mem::take(visible);
                *visible = self.inside("steps", |c| {
                    c.walk_on(&tx.steps, before, certain, counts, true, lookup)
                });
            }
            Entry::Fail(fail) => self.walk_fail(fail, visible, counts),
            Entry::Wait(wait) => {
                self.check_wait(wait, visible, in_tx);
                // A named event wait's output, `{payload, at, timedOut}`, reads as `${name.payload}`.
                if let (Some(name), Some(_)) = (&wait.name, &wait.wait.event) {
                    visible.insert(name.clone(), None);
                }
            }
            Entry::Step(step) => self.walk_step(step, visible, certain, counts, in_tx, lookup),
        }
    }

    fn walk_fail(&mut self, fail: &FailEntry, visible: &Visible, counts: bool) {
        let at = At::new(format!("fail \"{}\"", fail.fail), "");
        if let Some(cond) = &fail.condition {
            self.check_if(cond, visible, &at.on("if"));
        }
        let depth = self.context.len();
        self.assume(fail.condition.as_deref());
        if let Some(msg) = &fail.message {
            self.check_value(
                &Value::String(msg.clone()),
                Some(&JsonSchema::kind("string")),
                visible,
                &at.part(", message", "message"),
                LOOSE,
            );
        }
        self.context.truncate(depth);
        self.assume_not(fail.condition.as_deref());
        if counts && !self.fails.contains_key(&fail.fail) {
            self.fails
                .insert(fail.fail.clone(), "a \"fail\" entry".to_owned());
        }
    }

    fn check_wait(&mut self, wait: &crate::ir::WaitEntry, visible: &Visible, in_tx: bool) {
        if in_tx {
            self.tell(
                Code::InTransaction,
                &At::field("wait"),
                "a \"wait\" entry cannot run inside a \"transaction\" block.".to_owned(),
            );
        }
        let spec = &wait.wait;
        for (field, text) in [("event", &spec.event), ("timeout", &spec.timeout)] {
            if let Some(text) = text.as_ref().filter(|text| text.contains("${")) {
                let at = At::new(format!("wait, {field}"), format!("wait.{field}"));
                let kind = JsonSchema::kind("string");
                self.check_value(
                    &Value::String(text.clone()),
                    Some(&kind),
                    visible,
                    &at,
                    LOOSE,
                );
            }
        }
        let kinds = [
            spec.duration.is_some(),
            spec.until.is_some(),
            spec.event.is_some(),
        ];
        for (field, text) in [("for", &spec.duration), ("timeout", &spec.timeout)] {
            if let Some(text) = text {
                self.check_wait_fits(field, text);
            }
        }
        if kinds.iter().filter(|set| **set).count() != 1 {
            self.tell(
                Code::BadWait,
                &At::field("wait"),
                "\"wait\" must specify exactly one of \"for\", \"until\" or \"event\".".to_owned(),
            );
        }
        self.check_wait_timeout(spec);
        if let Some(dur) = &wait.wait.duration
            && !dur.contains("${")
            && parse_duration_ms(dur).is_err()
        {
            self.tell(
                Code::BadTime,
                &At::field("wait.for"),
                format!("invalid \"wait.for\" duration \"{dur}\"."),
            );
        }
        if let Some(ts) = &wait.wait.until
            && !ts.contains("${")
            && parse_rfc3339_ms(ts).is_err()
        {
            self.tell(
                Code::BadTime,
                &At::field("wait.until"),
                format!("invalid \"wait.until\" RFC3339 timestamp \"{ts}\"."),
            );
        }
    }

    fn check_wait_timeout(&mut self, spec: &crate::ir::WaitSpec) {
        if let Some(timeout) = &spec.timeout {
            if spec.event.is_none() {
                self.tell(
                    Code::BadWait,
                    &At::field("wait.timeout"),
                    "\"wait.timeout\" only applies to an \"event\" wait.".to_owned(),
                );
            } else if !timeout.contains("${") && parse_duration_ms(timeout).is_err() {
                self.tell(
                    Code::BadTime,
                    &At::field("wait.timeout"),
                    format!("invalid \"wait.timeout\" duration \"{timeout}\"."),
                );
            }
        } else if spec.on_timeout != OnTimeout::Fail {
            let line = "\"wait.onTimeout\" needs a \"timeout\".".to_owned();
            self.tell(Code::BadWait, &At::field("wait.onTimeout"), line);
        }
    }

    fn walk_conditions<F: Fn(&str) -> Option<NodeShape>>(
        &mut self,
        branches: &[Branch],
        visible: &mut Visible,
        counts: bool,
        in_tx: bool,
        lookup: &F,
    ) {
        let had_prev = visible.contains_key("prev");
        let mut ends = Vec::with_capacity(branches.len());
        let mut exhaustive = false;
        let mut going_on = Vec::new();
        let mut skippable = BTreeSet::new();
        // The first branch whose condition holds runs: a later one, `else` included, also knows
        // that every earlier condition failed (BLOK-180).
        let mut failed: Vec<ConditionExpr> = Vec::new();
        for (index, branch) in branches.iter().enumerate() {
            let at = At::new("conditions", format!("conditions[{index}].if"));
            let list = format!("conditions/{index}/{}", branch_list(branch).0);
            let steps = match branch {
                Branch::If { condition, steps } => {
                    self.check_if(condition, visible, &at);
                    (steps, Some(condition.as_str()))
                }
                Branch::Else { steps } => {
                    exhaustive = true;
                    (steps, None)
                }
            };
            let (steps, guard) = steps;
            let depth = self.context.len();
            self.context.extend(failed.iter().cloned());
            self.assume(guard);
            // A branch's steps are read only inside it, so are their guards: another branch may
            // use the same names.
            let guards = self.guards.clone();
            let end = self.inside(list, |c| {
                c.walk(steps, visible.clone(), false, counts, in_tx, lookup)
            });
            if join::goes_on(branch) {
                going_on.push(end.clone());
                skippable.extend(self.guards.keys().cloned());
            }
            ends.push(end);
            self.guards = guards;
            self.context.truncate(depth);
            if let Some(parsed) = guard.and_then(|c| parse_condition(c).ok()) {
                failed.push(ConditionExpr::Not(Box::new(parsed)));
            }
        }
        // Past the block, a first branch that always stops the run was not taken.
        for branch in branches.iter().take_while(|b| !join::goes_on(b)) {
            if let Branch::If { condition, .. } = branch {
                self.assume_not(Some(condition));
            }
        }
        let covered = exhaustive && ends.iter().all(|end| end.contains_key("prev"));
        let first_prev = ends.first().and_then(|e| e.get("prev")).cloned().flatten();
        let same = covered
            && ends
                .iter()
                .all(|end| end.get("prev").and_then(Option::as_ref) == first_prev.as_ref());
        if covered || had_prev {
            visible.insert("prev".to_owned(), if same { first_prev } else { None });
        }
        if exhaustive {
            let joined = join::join_ends(&going_on, visible, |step| skippable.contains(step));
            visible.extend(joined.steps);
            self.mixed.extend(joined.mixed);
        }
    }

    fn walk_step<F: Fn(&str) -> Option<NodeShape>>(
        &mut self,
        step: &Step,
        visible: &mut Visible,
        certain: bool,
        counts: bool,
        in_tx: bool,
        lookup: &F,
    ) {
        let at = At::new(format!("step \"{}\"", step.name), "");
        if step.off {
            // What is in it is checked once it is on again.
            self.turned_off(step);
            return;
        }
        if let Some(cond) = &step.condition {
            self.check_if(cond, visible, &at.on("if"));
        }
        self.check_deadline(step, &at);
        let shape = lookup(&step.node);
        if let Some(catch) = &step.catch {
            self.check_catch(step, catch, shape.as_ref(), in_tx, &at);
        }
        if let Some(found) = &shape {
            self.check_ends(step, found, &at);
            // An `onError` that always ends in a `fail` answers with that code instead.
            if counts && !step.on_error.as_deref().is_some_and(always_fails) {
                self.note_step_errors(&at, step, found);
            }
            if in_tx {
                self.check_tx_step(&at, step, found);
            }
            self.check_step_connections(&at, step, &found.connections);
        } else {
            self.tell(
                Code::UnknownNode,
                &at.on("node"),
                format!("{at}: uses \"{}\", which is not a known node.", step.node),
            );
        }

        let depth = self.context.len();
        self.assume(step.condition.as_deref());
        let mut inside = self.resolve_each_scope(step, visible, certain, &at);
        if step.until.is_some() {
            inside.insert(step.name.clone(), answered_before(step, shape.as_ref()));
        }
        let given = self.check_step_inputs(step, shape.as_ref(), &inside, certain, &at);
        self.check_sealed_reads(step, &inside, certain, &at);
        self.check_step_stream(step, shape.as_ref(), &inside, in_tx, &at);

        if let Some(on_error) = &step.on_error {
            let mut err_scope = visible.clone();
            err_scope.insert("error".to_owned(), Some(error_shape()));
            self.inside("onError", |c| {
                c.walk(on_error, err_scope, false, counts, in_tx, lookup)
            });
        }

        let node_output = shape.and_then(|s| s.output);
        let output = item_output(step, node_output, given);
        self.check_until(step, inside, output.clone(), &at);
        let result_shape = whole_output(step, output);

        if let Some(undo) = &step.undo {
            let mut undo_scope = visible.clone();
            undo_scope.insert(step.name.clone(), result_shape.clone());
            undo_scope.insert("error".to_owned(), Some(error_shape()));
            self.inside("undo", |c| {
                c.walk(undo, undo_scope, false, false, false, lookup)
            });
        }
        self.context.truncate(depth);
        self.remember_step(step, visible, result_shape);
    }

    fn turned_off(&mut self, step: &Step) {
        self.off.insert(step.name.clone());
        if let Some(catch) = &step.catch {
            self.off.insert(catch.name.clone());
        }
    }

    /// A node that listens to a broker never ends, so it is no step.
    fn check_ends(&mut self, step: &Step, found: &NodeShape, at: &At) {
        if found.effects.iter().any(|e| e == crate::STREAM_SOURCE) {
            let line = format!(
                "{at}: \"{}\" listens to a broker without end, so it is no step. Name it in a `stream` trigger's \"source\".",
                step.node
            );
            self.tell(Code::UnfitNode, &at.on("node"), line);
        }
    }

    /// The errors a step can fail with: each its node declares, but one only some inputs raise
    /// (`errorInputs`) when the step sets none of them; `sql_expect_failed` needs `expect` on any
    /// node, as before `errorInputs` (ADR 0027).
    fn note_step_errors(&mut self, at: &At, step: &Step, found: &NodeShape) {
        for code in &found.errors {
            if step.catch.as_ref().is_some_and(|catch| catch.takes(code)) {
                continue;
            }
            let accepted = found.input.as_ref();
            if step_raises(code, &found.error_inputs, accepted, &step.inputs) {
                self.fails
                    .entry(code.clone())
                    .or_insert_with(|| at.to_string());
            }
        }
    }

    fn check_deadline(&mut self, step: &Step, at: &At) {
        let Some(deadline) = &step.deadline else {
            return;
        };
        let at = at.on("deadline");
        let Ok(due) = parse_duration_ms(deadline) else {
            let line = format!("{at}: invalid \"deadline\" duration \"{deadline}\".");
            self.tell(Code::BadTime, &at, line);
            return;
        };
        if self.run_limits.shortest().is_some_and(|most| most < due) {
            let line = format!(
                "{at}: its \"deadline\" ({deadline}) is longer than the workflow's \"timeout\", so it would never alert. Make the timeout longer or the deadline shorter."
            );
            self.tell(Code::BadTime, &at, line);
        }
    }

    /// The workflow's `timeout`, a wrong one reported.
    fn run_limits(&mut self) -> crate::RunLimitsMs {
        let timeout = self.workflow.timeout.as_ref();
        let limits = timeout.map(crate::RunTimeout::limits);
        limits
            .unwrap_or(Ok(crate::RunLimitsMs::default()))
            .unwrap_or_else(|why| {
                self.tell(Code::BadTime, &At::field("timeout"), why);
                crate::RunLimitsMs::default()
            })
    }

    /// A wait as long as the whole run may take never ends well.
    fn check_wait_fits(&mut self, field: &str, text: &str) {
        let long = |most| parse_duration_ms(text).is_ok_and(|ms| ms >= most);
        if self.run_limits.total.is_some_and(long) {
            let line = format!(
                "a \"wait\" with \"{field}\": \"{text}\" lasts as long as the workflow's \"timeout\" lets the whole run take. Make the timeout longer, or write {{ \"running\": \"..\" }} to leave the waits out of it."
            );
            self.tell(Code::BadTime, &At::field(format!("wait.{field}")), line);
        }
    }

    /// A step's `catch` (BLOK-378): codes the step can fail with, and nothing a failure leaves to
    /// undo or roll back, since the run goes on.
    fn check_catch(
        &mut self,
        step: &Step,
        catch: &Catch,
        found: Option<&NodeShape>,
        in_tx: bool,
        at: &At,
    ) {
        if in_tx {
            let line = format!(
                "{at}: a step inside a \"transaction\" block takes no \"catch\": its failure rolls the block back."
            );
            self.tell(Code::InTransaction, &at.on("catch"), line);
        }
        if catch.items && step.each.is_none() {
            let line = format!(
                "{at}: its \"catch\" has \"items\", which takes the failure of each item of an \"each\", and the step has no \"each\"."
            );
            self.tell(Code::BadCatch, &at.on("catch.items"), line);
        }
        if catch.items && step.until.is_some() {
            let line = format!(
                "{at}: \"until\" reads what each item answered, so an item whose failure \"catch\" takes (\"items\") has nothing for it. Leave one of the two out."
            );
            self.tell(Code::BadCatch, &at.on("catch.items"), line);
        }
        let Some(found) = found else {
            return;
        };
        if found.undoes {
            let line = format!(
                "{at}: the workflow it runs has an \"undo\", so the step takes no \"catch\": the run would go on with work left to undo. Put the \"catch\" on the step inside it that may fail."
            );
            self.tell(Code::BadCatch, &at.on("catch"), line);
        }
        for code in catch.codes.iter().flatten() {
            let mut host = HOST_ERRORS.iter().chain(&crate::ACCOUNT_CODES);
            let away = found.connects && code == MISSING_CONNECTION;
            if !away && !found.errors.contains(code) && !host.any(|known| known == code) {
                let line = format!(
                    "{at}: its \"catch\" names \"{code}\", which it never fails with. It fails with: {}.",
                    found.errors.join(", ")
                );
                self.tell(Code::BadCatch, &at.on("catch.codes"), line);
            }
        }
    }

    /// The error a `catch` names is read where the step failed, and the step where it did not:
    /// each is guarded as a step its `if` may skip.
    fn remember_caught(
        &mut self,
        step: &Step,
        catch: &Catch,
        visible: &mut Visible,
        shape: Option<JsonSchema>,
    ) {
        let name = &catch.name;
        let worked = match &step.condition {
            Some(cond) => format!("({cond}) && ${{{name}}} == null"),
            None => format!("${{{name}}} == null"),
        };
        for (read, guard) in [(&step.name, worked), (name, format!("${{{name}}} != null"))] {
            if let Ok(parsed) = parse_condition(&guard) {
                self.guards.insert(read.clone(), (guard, parsed));
            }
        }
        visible.insert(step.name.clone(), shape);
        visible.insert(name.clone(), Some(error_shape()));
        if visible.contains_key("prev") {
            visible.insert("prev".to_owned(), None);
        }
    }

    /// The errors a `catch` took item by item: a list, empty when every item worked, there
    /// whenever the step ran.
    fn remember_refused_items(&mut self, step: &Step, catch: &Catch, visible: &mut Visible) {
        let guard = step.condition.as_ref();
        if let Some((cond, parsed)) = guard.and_then(|c| Some((c, parse_condition(c).ok()?))) {
            self.guards
                .insert(catch.name.clone(), (cond.clone(), parsed));
        }
        let mut error = error_shape();
        let props = error.properties.get_or_insert_default();
        props.insert("index".to_owned(), JsonSchema::kind("integer"));
        visible.insert(catch.name.clone(), Some(JsonSchema::array(error)));
    }

    /// Makes a step's output readable after it; a step with an `if` keeps its guard, and is not
    /// `prev`.
    fn remember_step(&mut self, step: &Step, visible: &mut Visible, shape: Option<JsonSchema>) {
        if let Some(catch) = step.catch.as_ref().filter(|catch| !catch.items) {
            self.remember_caught(step, catch, visible, shape);
            return;
        }
        if let Some(catch) = &step.catch {
            self.remember_refused_items(step, catch, visible);
        }
        if let Some(cond) = &step.condition {
            if visible.contains_key("prev") {
                visible.insert("prev".to_owned(), None);
            }
            if let Ok(parsed) = parse_condition(cond) {
                self.guards
                    .insert(step.name.clone(), (cond.clone(), parsed));
            }
            visible.insert(step.name.clone(), shape);
        } else {
            visible.insert(step.name.clone(), shape.clone());
            visible.insert("prev".to_owned(), shape);
        }
    }

    /// Takes `condition` as holding from here until the caller truncates `context` back.
    fn assume(&mut self, condition: Option<&str>) {
        if let Some(parsed) = condition.and_then(|c| parse_condition(c).ok()) {
            self.context.push(parsed);
        }
    }

    /// Takes `condition` as not holding, the same way.
    fn assume_not(&mut self, condition: Option<&str>) {
        if let Some(parsed) = condition.and_then(|c| parse_condition(c).ok()) {
            self.context.push(ConditionExpr::Not(Box::new(parsed)));
        }
    }

    /// A read of a step its `if` may have skipped is refused unless the conditions in force
    /// imply that `if` (BLOK-151).
    fn check_ran(&mut self, root: &str, shown: &str, at: &At) {
        if self.ran_here(root) {
            return;
        }
        let guard = self.guards.get(root).map_or("", |(text, _)| text.as_str());
        let line = format!(
            "{at}: {shown} reads step \"{root}\", which may not have run at this point: its \"if\" or \"catch\" ({guard}) may leave it out. Give this an \"if\" that implies it, or test ${{{root}.<field>}} != null first."
        );
        self.tell(Code::MayNotHaveRun, at, line);
    }

    /// Whether `step`, which an `if` may skip, has surely run where the checker is.
    fn ran_here(&self, step: &str) -> bool {
        let Some((_, guard)) = self.guards.get(step) else {
            return true;
        };
        implies(&self.context, guard)
            || self
                .context
                .iter()
                .flat_map(proven_present)
                .any(|path| path.first().map(String::as_str) == Some(step))
    }

    fn check_tx_step(&mut self, at: &At, step: &Step, found: &NodeShape) {
        self.check_tx_effects(at, &step.node, &found.effects);
        let other_db = found
            .connections
            .iter()
            .find(|(handle, req)| req.provider == "sql" && step.connect.contains_key(*handle));
        if let Some((handle, _)) = other_db {
            let line = format!(
                "{at}: binds \"{handle}\" to another database, which the block's transaction cannot hold. Move the step out of the \"transaction\" block."
            );
            self.tell(Code::InTransaction, &at.on("connect"), line);
        }
    }

    fn check_tx_effects(&mut self, at: &At, node: &str, effects: &[String]) {
        for effect in effects {
            if !TRANSACTIONAL_EFFECTS.contains(&effect.as_str()) {
                let line = format!(
                    "{at}: \"{node}\" declares effect \"{effect}\", which cannot run inside a transaction block: a rollback cannot undo it."
                );
                self.tell(Code::InTransaction, &at.on("node"), line);
            }
        }
    }

    fn check_step_connections(
        &mut self,
        at: &At,
        step: &Step,
        required: &BTreeMap<String, ConnectionRequirement>,
    ) {
        for (handle, sealed) in &step.sealed {
            let why = match required.get(handle) {
                Some(req) => sealed.problem(&req.provider),
                None => Some("is no connection of its contract"),
            };
            if let Some(why) = why {
                self.tell(
                    Code::BadConnection,
                    &at.on("sealed"),
                    format!("{at}: \"{}\", sealed \"{handle}\" {why}.", step.node),
                );
            }
        }
        for (handle, req) in required {
            let bound = step.connect.contains_key(handle) || step.sealed.contains_key(handle);
            if !req.optional && !bound {
                let line = format!(
                    "{at}: \"{}\" requires connection \"{handle}\" (provider \"{}\"). Bind it with `connect` or run: blokctl connection add {}",
                    step.node, req.provider, req.provider
                );
                self.tell(
                    Code::MissingConnection,
                    &at.on(&format!("connect.{handle}")),
                    line,
                );
            }
        }
    }

    /// A loop's `until` reads the item and, under the step's own name, what the item answered.
    fn check_until(
        &mut self,
        step: &Step,
        mut inside: Visible,
        output: Option<JsonSchema>,
        at: &At,
    ) {
        let Some(until) = &step.until else { return };
        let at = at.part(", until", "until");
        if step.each.is_none() {
            let line = format!("{at}: \"until\" stops an \"each\", and the step has none.");
            self.tell(Code::UnknownField, &at, line);
        }
        if step.concurrency.is_some_and(|at_once| at_once > 1) {
            let line = format!(
                "{at}: \"until\" is read after each item, so its items run one at a time: leave \"concurrency\" out."
            );
            self.tell(Code::UnknownField, &at, line);
        }
        inside.insert(step.name.clone(), output);
        self.check_if(until, &inside, &at);
    }

    fn resolve_each_scope(
        &mut self,
        step: &Step,
        visible: &Visible,
        certain: bool,
        at: &At,
    ) -> Visible {
        let Some(each_expr) = &step.each else {
            return visible.clone();
        };
        let list_shape = self.check_value(
            &Value::String(each_expr.clone()),
            None,
            visible,
            &at.part(", each", "each"),
            UseContext {
                certain: certain && step.condition.is_none(),
                required: true,
            },
        );
        if let Some(listed) = whole_placeholder(each_expr) {
            self.note_request(&listed, Some(&JsonSchema::kind("array")), false, at);
        }
        if let Some(kind) = list_shape.single_type()
            && kind != "array"
        {
            self.tell(
                Code::WrongType,
                &at.on("each"),
                format!("{at}: {each_expr} is {kind}, and \"each\" needs a list."),
            );
        }
        let mut inside = visible.clone();
        inside.insert("item".to_owned(), list_shape.items.map(|b| *b));
        inside
    }

    /// Checks what a step's `sealed` reads: each template is a text.
    fn check_sealed_reads(&mut self, step: &Step, inside: &Visible, certain: bool, at: &At) {
        for (handle, sealed) in &step.sealed {
            let read = [
                ("value", Some(&sealed.value), &["string"][..]),
                ("aad", sealed.aad.as_ref(), &["string", "integer"][..]),
            ];
            for (name, template, kinds) in read {
                let Some(template) = template else { continue };
                let mut expected = JsonSchema::any();
                let kinds = kinds.iter().map(|k| (*k).to_owned()).collect();
                expected.schema_type = Some(SchemaType::Multiple(kinds));
                self.check_value(
                    &Value::String(template.clone()),
                    Some(&expected),
                    inside,
                    &at.part(
                        &format!(", sealed \"{handle}\" {name}"),
                        &format!("sealed.{handle}.{name}"),
                    ),
                    UseContext {
                        certain: certain && step.condition.is_none() && step.each.is_none(),
                        required: true,
                    },
                );
            }
        }
    }

    /// Checks what a step makes of each piece its node writes (ADR 0071).
    fn check_step_stream(
        &mut self,
        step: &Step,
        shape: Option<&NodeShape>,
        inside: &Visible,
        in_tx: bool,
        at: &At,
    ) {
        let Some(stream) = &step.stream else {
            return;
        };
        self.streams = true;
        if in_tx {
            let line = format!(
                "{at}: a step in a \"transaction\" block cannot \"stream\": a rollback does not take back what the caller got."
            );
            self.tell(Code::InTransaction, &at.on("stream"), line);
        }
        let writes = shape.and_then(|shape| shape.writes.as_ref());
        if shape.is_some() && writes.is_none() {
            let line = format!(
                "{at}: has a \"stream\", and \"{}\" sends nothing while it works: a node declares \"writes\" in its contract and calls ctx.write, a workflow has a step with a \"stream\".",
                step.node
            );
            self.tell(Code::BadStream, &at.on("stream"), line);
        }
        let piece = writes.cloned().unwrap_or_else(JsonSchema::any);
        let mut visible = inside.clone();
        visible.insert("chunk".to_owned(), Some(piece));
        if let Some(cond) = &stream.condition {
            self.check_if(cond, &visible, &at.part(", stream if", "stream.if"));
        }
        if let Some(data) = &stream.data {
            self.check_value(
                data,
                None,
                &visible,
                &at.part(", stream data", "stream.data"),
                LOOSE,
            );
        }
        for (name, text) in [("event", &stream.event), ("id", &stream.id)] {
            if let Some(text) = text {
                let at = at.part(&format!(", stream {name}"), &format!("stream.{name}"));
                self.check_value(&Value::String(text.clone()), None, &visible, &at, LOOSE);
            }
        }
    }

    /// Checks a step's inputs against its node's; returns the type of what they render to.
    fn check_step_inputs(
        &mut self,
        step: &Step,
        shape: Option<&NodeShape>,
        inside: &Visible,
        certain: bool,
        at: &At,
    ) -> JsonSchema {
        let input_schema = shape.and_then(|s| s.input.as_ref());
        let accepted = input_schema.and_then(|s| s.properties.as_ref());
        let required_keys = input_schema
            .and_then(|s| s.required.as_ref())
            .map(Vec::as_slice)
            .unwrap_or_default();
        let allow_extras = matches!(
            input_schema.and_then(|s| s.additional_properties.as_ref()),
            Some(
                crate::schema::AdditionalProperties::Bool(true)
                    | crate::schema::AdditionalProperties::Schema(_)
            )
        );

        let mut given = BTreeMap::new();
        for (key, value) in step.inputs.iter() {
            if let Some(props) = accepted
                && !props.contains_key(key)
                && !allow_extras
            {
                let allowed: Vec<&str> = props.keys().map(String::as_str).collect();
                self.tell(
                    Code::UnknownField,
                    &at.on(&format!("inputs.{key}")),
                    format!(
                        "{at}: \"{}\" has no input \"{key}\". It takes: {}.",
                        step.node,
                        allowed.join(", ")
                    ),
                );
            }
            let expected = accepted.and_then(|props| props.get(key));
            let is_required = required_keys.iter().any(|req| req == key);
            let rendered = self.check_value(
                value,
                expected,
                inside,
                &at.part(&format!(", input \"{key}\""), &format!("inputs.{key}")),
                UseContext {
                    certain: certain && step.condition.is_none() && step.each.is_none(),
                    required: is_required,
                },
            );
            given.insert(key.clone(), rendered);
        }

        for req in required_keys {
            if !step.inputs.contains_key(req) {
                self.tell(
                    Code::MissingField,
                    &at.on(&format!("inputs.{req}")),
                    format!("{at}: \"{}\" needs input \"{req}\".", step.node),
                );
            }
        }
        let keys = given.keys().cloned().collect();
        JsonSchema::object(given, keys).closed()
    }

    /// The keys an object written in a step against the closed object its node takes there
    /// (BLOK-376): one it does not know, or lacks, fails every call.
    fn check_literal_keys(
        &mut self,
        map: &Map<String, Value>,
        expected: Option<&JsonSchema>,
        at: &At,
    ) {
        let Some((want, props)) = expected.and_then(|e| Some((e, e.properties.as_ref()?))) else {
            return;
        };
        if want.any_of.is_some() || want.one_of.is_some() || want.all_of.is_some() {
            return;
        }
        if want.is_closed() {
            for key in map.keys().filter(|key| !props.contains_key(*key)) {
                let takes: Vec<&str> = props.keys().map(String::as_str).collect();
                let line = format!(
                    "{at}: has \"{key}\", which is not taken there. It takes: {}.",
                    takes.join(", ")
                );
                self.tell(Code::UnknownField, &at.on(key), line);
            }
        }
        for key in want.required.iter().flatten() {
            let filled = props.get(key).is_some_and(|p| p.default.is_some());
            if !filled && !map.contains_key(key) {
                self.tell(
                    Code::MissingField,
                    &at.on(key),
                    format!("{at}: needs \"{key}\"."),
                );
            }
        }
    }

    fn check_value(
        &mut self,
        value: &Value,
        expected: Option<&JsonSchema>,
        visible: &Visible,
        at: &At,
        use_ctx: UseContext,
    ) -> JsonSchema {
        match value {
            Value::String(text) => self.check_string_value(text, expected, visible, at, use_ctx),
            Value::Array(items) => {
                let inner = UseContext {
                    certain: use_ctx.certain,
                    required: false,
                };
                let item_schema = expected.and_then(|e| e.items.as_deref());
                for (i, item) in items.iter().enumerate() {
                    self.check_value(item, item_schema, visible, &at.item(i), inner);
                }
                JsonSchema::kind("array")
            }
            Value::Object(map) => {
                let inner = UseContext {
                    certain: use_ctx.certain,
                    required: false,
                };
                let mut properties = BTreeMap::new();
                let mut required = Vec::new();
                self.check_literal_keys(map, expected, at);
                for (key, entry) in map {
                    let field_expected = expected
                        .and_then(|e| e.properties.as_ref())
                        .and_then(|p| p.get(key));
                    let field_shape =
                        self.check_value(entry, field_expected, visible, &at.key(key), inner);
                    properties.insert(key.clone(), field_shape);
                    required.push(key.clone());
                }
                JsonSchema::object(properties, required).closed()
            }
            literal => {
                let shape = literal_shape(literal);
                if !fits(Some(&shape), expected) {
                    let want = expected
                        .and_then(JsonSchema::single_type)
                        .unwrap_or("value");
                    self.tell(
                        Code::WrongType,
                        at,
                        format!("{at}: expects {want}, but got {literal}."),
                    );
                }
                if let Some(allowed) = expected.and_then(|e| e.enum_values.as_ref())
                    && !allowed.contains(literal)
                {
                    let rendered = Value::Array(allowed.clone());
                    self.tell(
                        Code::NotAllowed,
                        at,
                        format!("{at}: {literal} is not one of {rendered}."),
                    );
                }
                self.check_bounds(literal, expected, at);
                shape
            }
        }
    }

    fn check_string_value(
        &mut self,
        text: &str,
        expected: Option<&JsonSchema>,
        visible: &Visible,
        at: &At,
        use_ctx: UseContext,
    ) -> JsonSchema {
        if text.starts_with("js/") {
            let line = format!(
                "{at}: \"js/\" expressions are gone. Reference a value with ${{...}}, or move the logic into a node."
            );
            self.tell(Code::BadExpression, at, line);
            return JsonSchema::any();
        }
        let pieces = match parse_template(text) {
            Ok(p) => p,
            Err(msg) => {
                self.tell(Code::BadExpression, at, format!("{at}: {msg}"));
                return JsonSchema::any();
            }
        };
        let refs: Vec<&Vec<String>> = pieces
            .iter()
            .filter_map(|p| match p {
                TemplatePart::Path(path) => Some(path),
                TemplatePart::Literal(_) => None,
            })
            .collect();

        if refs.len() == 1 && pieces.len() == 1 {
            return self.check_whole_reference((text, refs[0]), expected, visible, at, use_ctx);
        }

        for path in &refs {
            self.shape_of(path, visible, at);
            self.note_request(path, None, use_ctx.certain, at);
        }

        let literal = JsonSchema::kind("string");
        if !fits(Some(&literal), expected) {
            let want = expected
                .and_then(JsonSchema::single_type)
                .unwrap_or("value");
            self.tell(
                Code::WrongType,
                at,
                format!("{at}: expects {want}, but got \"{text}\"."),
            );
        }
        if refs.is_empty()
            && let Some(allowed) = expected.and_then(|e| e.enum_values.as_ref())
            && !allowed.contains(&Value::String(text.to_owned()))
        {
            let rendered = Value::Array(allowed.clone());
            self.tell(
                Code::NotAllowed,
                at,
                format!("{at}: \"{text}\" is not one of {rendered}."),
            );
        }
        if refs.is_empty() {
            let written = pieces.iter().map(|piece| match piece {
                TemplatePart::Literal(text) => text.as_str(),
                TemplatePart::Path(_) => "",
            });
            self.check_bounds(&Value::String(written.collect()), expected, at);
        }
        literal
    }

    /// A value written in the workflow that its field would refuse each time it runs (BLOK-719).
    fn check_bounds(&mut self, value: &Value, expected: Option<&JsonSchema>, at: &At) {
        if let Some(why) = expected.and_then(|schema| out_of_bounds(schema, value)) {
            let line = format!("{at}: {value} is refused by its field, which {why}.");
            self.tell(Code::NotAllowed, at, line);
        }
    }

    /// A text that is one `${path}`: the value goes in with the type it has.
    fn check_whole_reference(
        &mut self,
        (text, path): (&str, &[String]),
        expected: Option<&JsonSchema>,
        visible: &Visible,
        at: &At,
        use_ctx: UseContext,
    ) -> JsonSchema {
        let shape = self.shape_of(path, visible, at);
        self.note_request(path, expected, use_ctx.certain && use_ctx.required, at);
        if use_ctx.certain {
            self.close_request(path, expected);
        }
        if !fits(shape.as_ref(), expected) {
            let kind = |shape: Option<&JsonSchema>| {
                let kind = shape.and_then(JsonSchema::single_type);
                kind.unwrap_or("value").to_owned()
            };
            let (want, got) = (kind(expected), kind(shape.as_ref()));
            let line = format!("{at}: expects {want}, but {text} is {got}.");
            self.tell(Code::WrongType, at, line);
        } else if let Some(why) = misfit(shape.as_ref(), expected, "") {
            let line = format!("{at}: {text} does not fit. In it, {why}.");
            self.tell(Code::WrongType, at, line);
        }
        shape.unwrap_or_default()
    }

    fn shape_of(&mut self, target: &[String], visible: &Visible, at: &At) -> Option<JsonSchema> {
        self.shape_of_in(target, visible, at, Reading::Value)
    }

    /// The type of `target` here, narrowed by what the conditions in force prove is there.
    fn shape_of_in(
        &mut self,
        target: &[String],
        visible: &Visible,
        at: &At,
        reading: Reading,
    ) -> Option<JsonSchema> {
        let (root, rest) = target.split_first()?;
        let shown = format!("${{{}}}", path_text(target));
        if visible.contains_key(root) && reading != Reading::Presence && !self.skip_ok {
            self.check_ran(root, &shown, at);
        }
        let proven: Vec<Vec<String>> = self.context.iter().flat_map(proven_present).collect();
        let narrow = |depth: usize, shape: &mut Option<JsonSchema>| {
            if let Some(shape) = shape
                && proven
                    .iter()
                    .any(|p| p.len() > depth && p[..=depth] == target[..=depth])
            {
                strip_null(shape);
            }
        };
        if !visible.contains_key(root) {
            self.unknown_root(root, &shown, at);
            return None;
        }
        let mut current = visible.get(root)?.clone();
        narrow(0, &mut current);
        let mut walked = root.clone();
        // A field read through an object that may be null reads null too (BLOK-180).
        let mut through_null = false;
        for (depth, field) in rest.iter().enumerate() {
            let shape = current.as_ref()?;
            if shape.kinds().is_some_and(|kinds| kinds.contains(&"null")) {
                if reading == Reading::Value && !NULL_READS_ON.contains(&root.as_str()) {
                    let line = reads_past_null(at, &shown, field, &walked);
                    self.tell(Code::MayBeNull, at, line);
                    return None;
                }
                through_null = true;
            }
            if shape.single_type() == Some("array") && field.bytes().all(|b| b.is_ascii_digit()) {
                current = item_of(shape);
            } else if shape.single_type() == Some("array") {
                let line = format!("{at}: \"{walked}\" is a list, so it has no field \"{field}\".");
                self.tell(Code::UnknownReference, at, line);
                return None;
            } else if let Some(props) = &shape.properties {
                if let Some(next) = props.get(field) {
                    current = Some(next.clone());
                } else if matches!(
                    shape.additional_properties,
                    Some(crate::schema::AdditionalProperties::Bool(false))
                ) {
                    let line = no_such_field(at, &walked, field, props.keys());
                    self.tell(Code::UnknownReference, at, line);
                    return None;
                } else {
                    return None;
                }
            } else {
                return None;
            }
            narrow(depth + 1, &mut current);
            walked = path_text(&target[..=depth + 1]);
        }
        if through_null && let Some(shape) = current.as_mut() {
            add_null(shape);
        }
        current
    }

    /// Why `${root...}` reads nothing here.
    fn unknown_root(&mut self, root: &str, shown: &str, at: &At) {
        if root == "ctx" {
            let line = format!(
                "{at}: {shown} uses \"ctx\", which is gone. Write ${{request.body.x}} or ${{step-name.field}}."
            );
            self.tell(Code::BadExpression, at, line);
        } else if root == "auth" {
            let whose = self.given_by.as_ref().map_or_else(
                || "the trigger".to_owned(),
                |route| format!("the route of {route}, whose body it takes,"),
            );
            let line = format!(
                "{at}: {shown} reads \"auth\", but {whose} does not require authentication. Set auth.mode to \"required\"."
            );
            self.tell(Code::AuthNotRequired, at, line);
        } else if root == "prev" {
            let line =
                format!("{at}: {shown} has no single previous step here. Use the step's name.");
            self.tell(Code::UnknownReference, at, line);
        } else if self.off.contains(root) {
            let line = format!(
                "{at}: {shown} reads step \"{root}\", which is turned off (\"off\": true) and returns nothing. Turn it on, or turn this off too."
            );
            self.tell(Code::StepOff, at, line);
        } else if self.mixed.contains(root) {
            let line = format!(
                "{at}: {shown} reads step \"{root}\", whose outputs have different kinds (a list in one branch, an object in another). Give them one kind to read it after the block."
            );
            self.tell(Code::UnknownReference, at, line);
        } else if self.names.contains(root) {
            let line = format!(
                "{at}: {shown} reads step \"{root}\", which may not have run at this point."
            );
            self.tell(Code::MayNotHaveRun, at, line);
        } else {
            self.tell(
                Code::UnknownReference,
                at,
                format!("{at}: {shown} reads \"{root}\", which does not exist."),
            );
        }
    }

    /// Notes a read of the request by something that takes `expected`.
    fn note_request(
        &mut self,
        target: &[String],
        expected: Option<&JsonSchema>,
        need: bool,
        at: &At,
    ) {
        let kinds = expected.and_then(JsonSchema::kinds);
        if kinds.is_some_and(|kinds| !kinds.contains(&"null")) {
            self.optional.read(target, &self.context);
        }
        self.note_request_shape(target, expected, need, at);
    }

    /// [`Self::note_request`] by an `==` or `!=`, which takes null too.
    fn note_request_shape(
        &mut self,
        target: &[String],
        expected: Option<&JsonSchema>,
        need: bool,
        at: &At,
    ) {
        if target.first().map(String::as_str) != Some("request") {
            return;
        }
        let shown = format!("${{{}}}", path_text(target));
        self.check_request_text(target, expected, &shown, at);
        if target.get(1).map(String::as_str) == Some("params")
            && let Some(param) = target.get(2)
            && let Some(route) = self.route
            && !self.route_params.contains(param)
        {
            let line = format!(
                "{at}: {shown} reads a path parameter, but the path \"{route}\" has no \":{param}\"."
            );
            self.tell(Code::UnknownReference, at, line);
        }

        let http = self.workflow.trigger.as_ref().and_then(|t| t.http.as_ref());
        if target.get(1).map(String::as_str) == Some("live")
            && http.is_none_or(|h| h.live.is_none())
        {
            let line =
                format!("{at}: {shown} reads request.live, which only a route with \"live\" has.");
            self.tell(Code::UnknownReference, at, line);
        }

        let mut cursor = &mut self.request;
        for field in target.iter().skip(1) {
            if cursor.schema_type.is_none() {
                cursor.schema_type = Some(SchemaType::Single("object".to_owned()));
            }
            if need {
                let req = cursor.required.get_or_insert_with(Vec::new);
                if !req.contains(field) {
                    req.push(field.clone());
                }
            }
            let props = cursor.properties.get_or_insert_with(BTreeMap::new);
            cursor = props.entry(field.clone()).or_default();
        }
        let Some(expected) = expected else {
            return;
        };
        let mine = cursor.single_type().map(str::to_owned);
        let theirs = expected.single_type();
        if let (Some(m), Some(t)) = (mine.as_deref(), theirs)
            && m != t
            && !(is_numeric_kind(Some(m)) && is_numeric_kind(Some(t)))
        {
            let line = format!("{at}: {shown} is needed as {t} here and as {m} in another step.");
            self.tell(Code::WrongType, at, line);
            return;
        }
        let from = if need {
            expected.clone()
        } else {
            expected.without_required()
        };
        if let Some(t) = theirs
            && (mine.is_none() || t == "integer")
        {
            cursor.schema_type = Some(SchemaType::Single(t.to_owned()));
        }
        merge_schema_details(cursor, &from);
    }

    /// A part of the request handed whole to a closed input takes that input's fields only: a
    /// caller that knows it sends another one (a parent workflow, CORE-46) is told so by the
    /// check, not by a failed run.
    fn close_request(&mut self, target: &[String], expected: Option<&JsonSchema>) {
        if target.first().map(String::as_str) != Some("request")
            || !expected.is_some_and(JsonSchema::is_closed)
        {
            return;
        }
        let mut cursor = &mut self.request;
        for field in target.iter().skip(1) {
            let Some(next) = cursor.properties.as_mut().and_then(|p| p.get_mut(field)) else {
                return;
            };
            cursor = next;
        }
        cursor.additional_properties = Some(crate::schema::AdditionalProperties::Bool(false));
    }

    /// `${request.path}` is the path asked for, without its query, which `${request.rawQuery}` is
    /// as it was written; `${request.ip}` is the
    /// caller's address as text (an http route's peer, or the entry a
    /// private-network proxy added to `X-Forwarded-For`), and `${request.rawBody}` the exact
    /// bytes of the body as text (`${request.rawBase64}` in base64): none has fields or is a number.
    fn check_request_text(
        &mut self,
        target: &[String],
        expected: Option<&JsonSchema>,
        shown: &str,
        at: &At,
    ) {
        let (name, what) = match target.get(1).map(String::as_str) {
            Some(name @ "ip") => (name, "the caller's address as text"),
            Some(name @ "path") => (name, "the path the request asked for as text"),
            Some(name @ "rawQuery") => (name, "the query string as it was written"),
            Some(name @ "rawBody") => (name, "the exact bytes of the body as text"),
            Some(name @ "captcha") => (name, "what the form's captcha answered"),
            Some(name @ "rawBase64") => (name, "the exact bytes of the body in base64"),
            _ => return,
        };
        let field = format!("${{request.{name}}}");
        if target.len() > 2 {
            self.tell(
                Code::UnknownReference,
                at,
                format!("{at}: {shown} reads into {field}, which is {what}."),
            );
        } else if let Some(kind) = expected.and_then(JsonSchema::single_type)
            && kind != "string"
        {
            self.tell(
                Code::WrongType,
                at,
                format!("{at}: {field} is {what}, and {kind} is needed."),
            );
        }
    }

    fn check_if(&mut self, text: &str, visible: &Visible, at: &At) {
        match parse_condition(text) {
            Ok(parsed) => self.check_condition(&parsed, visible, at),
            Err(msg) => self.tell(Code::BadExpression, at, format!("{at}: {msg}")),
        }
    }

    /// Checks each comparison; a part of an `&&` is checked knowing the parts before it hold,
    /// as they do when it is evaluated.
    fn check_condition(&mut self, expr: &ConditionExpr, visible: &Visible, at: &At) {
        match expr {
            ConditionExpr::Compare(text, comparison) => {
                self.check_comparison(text, comparison, visible, at);
            }
            ConditionExpr::Not(inner) => self.check_condition(inner, visible, at),
            ConditionExpr::Any(items) => {
                for item in items {
                    self.check_condition(item, visible, at);
                }
            }
            ConditionExpr::All(items) => {
                let depth = self.context.len();
                for item in items {
                    self.check_condition(item, visible, at);
                    self.context.push(item.clone());
                }
                self.context.truncate(depth);
            }
        }
    }

    fn check_comparison(&mut self, text: &str, parsed: &Condition, visible: &Visible, at: &At) {
        // `==` and `!=` read a step its `if` skipped as null (BLOK-143): no need to have run.
        let reading = match parsed.op {
            Some(ConditionOp::Eq | ConditionOp::Ne) => Reading::Presence,
            _ => Reading::Condition,
        };
        let a_shape = self.shape_of_in(&parsed.left, visible, at, reading);
        let a = a_shape.as_ref().and_then(JsonSchema::single_type);
        let (Some(op), Some(rhs)) = (parsed.op, parsed.right.as_ref()) else {
            self.note_request(&parsed.left, Some(&JsonSchema::kind("boolean")), false, at);
            if let Some(kind) = a
                && kind != "boolean"
            {
                let line = format!(
                    "{at}: \"{text}\" is {kind}, not true or false. Compare it with a value."
                );
                self.tell(Code::WrongType, at, line);
            }
            return;
        };
        if op.is_ordered() {
            self.optional.read(&parsed.left, &self.context);
        }
        let b_shape = match rhs {
            ConditionRhs::Path(path) => {
                if op.is_ordered() {
                    self.optional.read(path, &self.context);
                }
                self.note_request_shape(&parsed.left, None, false, at);
                self.note_request_shape(path, None, false, at);
                self.shape_of_in(path, visible, at, reading)
            }
            ConditionRhs::Value(val) => {
                let lit = literal_shape(val);
                // `== null` asks whether the value is there, not what it is: it types nothing.
                let typed = (!val.is_null()).then_some(&lit);
                self.note_request_shape(&parsed.left, typed, false, at);
                Some(lit)
            }
        };
        let b = b_shape.as_ref().and_then(JsonSchema::single_type);
        let bad = if op.is_ordered() {
            !is_numeric_kind(a) || !is_numeric_kind(b)
        } else {
            // `== null` / `!= null` asks whether a value is there (an anonymous `${auth}` on an
            // `auth: optional` route is null), so it is fine whatever the value's kind.
            let presence = a == Some("null") || b == Some("null");
            a.is_some()
                && b.is_some()
                && a != b
                && !presence
                && !(is_numeric_kind(a) && is_numeric_kind(b))
        };
        if bad {
            let line = format!(
                "{at}: \"{text}\" compares {} with {}.",
                a.unwrap_or("something"),
                b.unwrap_or("something")
            );
            self.tell(Code::WrongType, at, line);
        }
    }

    /// A `response`'s names, cookie attributes and templates; it needs an http trigger.
    fn check_response(&mut self, visible: &Visible) {
        let Some(response) = &self.workflow.response else {
            return;
        };
        if self
            .workflow
            .trigger
            .as_ref()
            .and_then(|t| t.http.as_ref())
            .is_none()
        {
            let line = "\"response\" sets http headers and cookies, so the workflow needs an http trigger.";
            self.tell(Code::BadResponse, &At::field("response"), line);
        }
        self.check_page(response, visible);
        if response.absent_as_null && response.page.is_some() {
            let line = "\"response\" has \"page\" and \"absentAsNull\": a page leaves out the props a visit did not ask for. Take \"absentAsNull\" out.";
            self.tell(Code::BadResponse, &At::field("response.absentAsNull"), line);
        }
        if let Some(wait) = &response.wait {
            self.check_if(wait, visible, &At::new("response wait", "response.wait"));
        }
        for (to, at) in [
            (
                &response.redirect,
                At::new("response redirect", "response.redirect"),
            ),
            (
                &response.location,
                At::new("response location", "response.location"),
            ),
            (
                &response.status,
                At::new("response status", "response.status"),
            ),
        ] {
            if let Some(to) = to {
                self.check_value(&Value::String(to.clone()), None, visible, &at, LOOSE);
            }
        }
        if response.redirect.is_some() && response.location.is_some() {
            self.tell(
                Code::BadResponse,
                &At::field("response.location"),
                "\"response\" has both \"redirect\" and \"location\"; keep one.".to_owned(),
            );
        }
        for (name, value) in &response.headers {
            let at = At::new(
                format!("response header \"{name}\""),
                format!("response.headers.{name}"),
            );
            if !crate::response::is_token(name) || name.eq_ignore_ascii_case("set-cookie") {
                let line = format!(
                    "{at}: is not a header name this route can set (cookies go in \"cookies\")."
                );
                self.tell(Code::BadResponse, &at, line);
            }
            self.check_value(&Value::String(value.clone()), None, visible, &at, LOOSE);
        }
        self.check_cookies(response, visible);
    }

    fn check_cookies(&mut self, response: &crate::HttpResponse, visible: &Visible) {
        for (name, cookie) in &response.cookies {
            let at = At::new(
                format!("response cookie \"{name}\""),
                format!("response.cookies.{name}"),
            );
            if !crate::response::is_token(name) {
                self.tell(
                    Code::BadResponse,
                    &at,
                    format!("{at}: is not a cookie name."),
                );
            }
            if let Some(problem) = cookie.problem() {
                self.tell(Code::BadResponse, &at, format!("{at}: {problem}."));
            }
            self.check_value(
                &Value::String(cookie.value.clone()),
                None,
                visible,
                &at,
                LOOSE,
            );
            if let Some(MaxAge::From(template)) = &cookie.max_age {
                let at = at.part(" maxAge", "maxAge");
                self.check_value(&Value::String(template.clone()), None, visible, &at, LOOSE);
            }
        }
    }

    /// A page's component, and its props, shared props and flash templates.
    fn check_page(&mut self, response: &crate::HttpResponse, visible: &Visible) {
        if let Some(page) = response
            .page
            .as_deref()
            .filter(|p| !crate::response::is_component(p))
        {
            let line = format!(
                "response page \"{page}\": is not a component name (`Orders/Show`: letters, digits, `_` and `-`, joined by `/`)."
            );
            self.tell(Code::BadResponse, &At::field("response.page"), line);
        }
        let has_props = !response.props.is_empty() || !response.share.is_empty();
        if has_props && response.page.is_none() {
            let line = "response props: only a page has props; set \"page\" or remove \"props\" and \"share\".";
            self.tell(Code::BadResponse, &At::field("response.props"), line);
        }
        for (name, value) in &response.share {
            let at = At::new(
                format!("response share \"{name}\""),
                format!("response.share.{name}"),
            );
            self.check_value(&Value::String(value.clone()), None, visible, &at, LOOSE);
        }
        for (name, value) in &response.flash {
            let at = At::new(
                format!("response flash \"{name}\""),
                format!("response.flash.{name}"),
            );
            self.check_value(value, None, visible, &at, LOOSE);
        }
    }

    fn check_http_trigger(&mut self) {
        let Some(http) = self.workflow.trigger.as_ref().and_then(|t| t.http.as_ref()) else {
            return;
        };
        if !http.path.starts_with('/') {
            let line = format!(
                "The trigger's path is \"{}\". A path starts with \"/\", like \"/orders\".",
                http.path
            );
            self.tell(Code::BadTrigger, &At::field("trigger.http.path"), line);
        }
        self.bad_trigger("trigger.http.aliases", alias_problems(http));
        let wildcards = http.routes().filter_map(|(_, path)| wildcard_problem(path));
        self.bad_trigger("trigger.http.path", wildcards);
        self.bad_trigger("trigger.http", crate::http_lines::problems(http));
        self.bad_trigger("trigger.http.frames", crate::http_frames::problems(http));
        self.bad_trigger(
            "trigger.http.live",
            crate::http_live::problems(self.workflow, http),
        );
        self.bad_trigger(
            "trigger.http.stream",
            crate::http_stream::problems(self.workflow, http),
        );
        self.bad_trigger(
            "trigger.http.form",
            crate::http_form::problems(self.workflow, http),
        );
        if let Some(shape) = &http.error_body {
            self.bad_trigger("trigger.http.errorBody", shape.problems());
        }
        if let Some(cors) = &http.cors {
            self.bad_trigger("trigger.http.cors", cors.problems());
        }
        self.bad_trigger(
            "trigger.http.fromAnySite",
            crate::http_cors::any_site_problems(http),
        );
        self.check_statuses(http);
        self.check_signature(http);
    }

    /// Every error a run can end with has a status, and the route's own status is a success.
    fn check_statuses(&mut self, http: &HttpTrigger) {
        for (code, who) in self.fails.clone() {
            if !http.errors.contains_key(&code) {
                let line = format!(
                    "{who} can fail with \"{code}\", and the trigger gives that no status, so a caller would get a 500. Give \"{code}\" a status in the trigger's errors."
                );
                self.tell(Code::MissingStatus, &At::field("trigger.http.errors"), line);
            }
        }
        for code in http.idempotency.iter().flat_map(|i| &i.retry_on) {
            if !http.errors.contains_key(code) {
                let line = format!(
                    "The trigger's idempotency.retryOn names \"{code}\", which its errors do not. Give \"{code}\" a status there, or take it out."
                );
                self.tell(
                    Code::MissingStatus,
                    &At::field("trigger.http.idempotency.retryOn"),
                    line,
                );
            }
        }
        if let Some(status) = http.status
            && !(200..=299).contains(&status)
        {
            let line = format!(
                "The trigger's status is {status}. A successful answer has a status from 200 to 299."
            );
            self.tell(Code::BadTrigger, &At::field("trigger.http.status"), line);
        }
    }

    fn check_signature(&mut self, http: &HttpTrigger) {
        let Some(sig) = &http.signature else {
            return;
        };
        if http.method == HttpMethod::Get {
            let line = "A signature is made over the body of a request, and a GET has none. Make the trigger a POST.";
            self.tell(Code::BadTrigger, &At::field("trigger.http.method"), line);
        }
        let scheme = match sig.scheme {
            SignatureScheme::Hmac => "hmac",
            SignatureScheme::Token => "token",
            _ => return,
        };
        if sig.header.as_deref().unwrap_or("").is_empty() {
            let line = format!(
                "A signature with the scheme \"{scheme}\" needs \"header\": the header that carries it."
            );
            let field = At::field("trigger.http.signature.header");
            self.tell(Code::BadTrigger, &field, line);
        }
    }

    fn check_non_http_triggers(&mut self) {
        let Some(trigger) = &self.workflow.trigger else {
            return;
        };
        let needed = required_paths(&self.request);
        self.check_given(trigger, &needed);
        if let Some(cron) = &trigger.cron {
            self.check_cron_trigger(cron, &needed);
        }
        if let Some(queue) = &trigger.queue
            && queue.name.is_empty()
        {
            self.tell(
                Code::BadTrigger,
                &At::field("trigger.queue.name"),
                "A queue trigger needs the name of its queue.".to_owned(),
            );
        }
        if let Some(stream) = &trigger.stream {
            self.bad_trigger("trigger.stream", stream.problems());
        }
        if let Some(channel) = &trigger.channel {
            self.bad_trigger("trigger.channel", channel.problems(self.workflow));
            self.check_written_body(&channel.body(), &needed, ("channel", "The channel"));
        }
        if let Some(runs) = &trigger.runs {
            self.bad_trigger("trigger.runs", runs.problems());
            self.check_host_body(&needed, "runs", &crate::RunsTrigger::sample());
        }
        if trigger.release.is_some() {
            self.check_host_body(&needed, "release", &crate::ReleaseTrigger::sample());
        }
        if let Some(mcp) = &trigger.mcp {
            self.check_mcp_trigger(mcp);
        }
    }

    /// What the steps need of the request is there whatever starts the workflow.
    fn check_given(&mut self, trigger: &crate::ir::Trigger, needed: &[Vec<String>]) {
        for (label, present, given) in given_by(trigger) {
            if !present {
                continue;
            }
            for target in needed
                .iter()
                .filter(|p| p.first().is_none_or(|part| !given.contains(&part.as_str())))
            {
                let line = format!(
                    "It is started by {label}, but a step needs ${{request.{}}}. Read it from the body.",
                    target.join(".")
                );
                self.tell(Code::RequestNotGiven, &At::field("trigger"), line);
            }
        }
    }

    fn check_mcp_trigger(&mut self, mcp: &crate::ir::McpTrigger) {
        if let Some(tool) = &mcp.tool
            && !TOOL_NAME_RE.is_match(tool)
        {
            let line = format!(
                "\"{tool}\" cannot be a tool name. Use letters, digits, \"_\" and \"-\", 64 at most."
            );
            self.tell(Code::BadTrigger, &At::field("trigger.mcp.tool"), line);
        }
        if mcp.title.as_deref().is_some_and(|t| t.trim().is_empty()) {
            self.tell(
                Code::BadTrigger,
                &At::field("trigger.mcp.title"),
                "The tool's title is empty. Write one or leave it out.".to_owned(),
            );
        }
        let hints = &mcp.annotations;
        if hints.read_only_hint == Some(true) && hints.destructive_hint == Some(true) {
            let line = "The tool's annotations say that it only reads and that it destroys. Set one of readOnlyHint and destructiveHint.";
            self.tell(
                Code::BadTrigger,
                &At::field("trigger.mcp.annotations"),
                line,
            );
        }
        self.check_tool_arguments(mcp);
        let desc = mcp
            .description
            .as_deref()
            .or(self.workflow.description.as_deref());
        if desc.unwrap_or("").is_empty() {
            let line = "It is a tool for agents and has no description, and the description is how an agent chooses a tool. Give the workflow a description.";
            self.tell(Code::BadTrigger, &At::field("description"), line);
        }
    }

    /// The arguments of a tool are one object, with one schema: the route's `body`, when the
    /// workflow has a route too.
    fn check_tool_arguments(&mut self, mcp: &crate::ir::McpTrigger) {
        let Some(body) = &mcp.body else {
            return;
        };
        let trigger = self.workflow.trigger.as_ref();
        if trigger.is_some_and(|t| t.http.is_some()) {
            let line = "Its http and mcp triggers run the same steps, so they take the same body. Declare it in the http trigger; the tool uses that one.";
            self.tell(Code::BadTrigger, &At::field("trigger.mcp.body"), line);
        }
        if body.single_type().is_some_and(|kind| kind != "object") {
            self.tell(
                Code::BadTrigger,
                &At::field("trigger.mcp.body"),
                "The tool's body is not an object, and an agent sends one.".to_owned(),
            );
        }
    }

    fn check_cron_trigger(&mut self, cron: &crate::ir::CronTrigger, needed: &[Vec<String>]) {
        let at = format!("The schedule \"{}\"", cron.schedule);
        let schedule = At::field("trigger.cron.schedule");
        let zone = cron.timezone.as_deref().unwrap_or("UTC");
        match parse_time_zone(zone).and_then(|_| {
            let parsed = parse_schedule(&cron.schedule)?;
            let epoch = DateTime::from_timestamp(0, 0).unwrap_or_default();
            next_run(&parsed, epoch, zone)
        }) {
            Ok(_) => {}
            Err(ScheduleError::Syntax(msg)) => {
                let line = format!("{at} cannot be read: {msg}.");
                self.tell(Code::BadTrigger, &schedule, line);
            }
            Err(ScheduleError::NeverHappens) => {
                self.tell(Code::BadTrigger, &schedule, format!("{at} never happens."));
            }
            Err(ScheduleError::InvalidTimeZone(_)) => {
                let line = format!(
                    "\"{zone}\" is not a time zone. Use a name such as \"Europe/Lisbon\", or leave it out for UTC."
                );
                self.tell(Code::BadTrigger, &At::field("trigger.cron.timezone"), line);
            }
        }

        let body = cron
            .body
            .clone()
            .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
        self.check_written_body(&body, needed, ("cron", "The schedule"));
    }

    /// The body a `trigger` writes for its runs holds what the steps read.
    /// The body is the host's, so what the steps need has to be in it.
    fn check_host_body(&mut self, needed: &[Vec<String>], trigger: &str, sample: &Value) {
        let body = serde_json::json!({ "body": sample });
        let has: Vec<&String> = body["body"]
            .as_object()
            .into_iter()
            .flat_map(|m| m.keys())
            .collect();
        for path in needed
            .iter()
            .filter(|p| p.first().is_some_and(|part| part == "body"))
        {
            if dig_json(&body, path).is_none() {
                let has: Vec<&str> = has.iter().map(|key| key.as_str()).collect();
                let line = format!(
                    "The body of a workflow with a {trigger} trigger has no {}. It has {}.",
                    path[1..].join("."),
                    has.join(", ")
                );
                self.tell(
                    Code::RequestNotGiven,
                    &At::field(format!("trigger.{trigger}")),
                    line,
                );
            }
        }
    }

    fn check_written_body(
        &mut self,
        body: &Value,
        needed: &[Vec<String>],
        (trigger, starter): (&str, &str),
    ) {
        let mut root = serde_json::Map::new();
        root.insert("body".to_owned(), body.clone());
        let root_val = Value::Object(root);
        let absent: Vec<String> = needed
            .iter()
            .filter(|p| {
                p.first().map(String::as_str) == Some("body") && dig_json(&root_val, p).is_none()
            })
            .map(|p| p[1..].join("."))
            .collect();
        if !absent.is_empty() {
            let pronoun = if absent.len() == 1 { "it" } else { "them" };
            let line = format!(
                "{starter} starts it with a body that lacks: {}. Write {pronoun} in the {trigger} trigger's body.",
                absent.join(", ")
            );
            self.tell(
                Code::MissingField,
                &At::field(format!("trigger.{trigger}.body")),
                line,
            );
        } else if let Some(body_schema) =
            self.request.properties.as_ref().and_then(|p| p.get("body"))
            && let Some(why) = misfit(Some(&written_shape(body)), Some(body_schema), "")
        {
            self.tell(
                Code::WrongType,
                &At::field(format!("trigger.{trigger}.body")),
                format!(
                    "The {trigger} trigger's body does not fit what the steps read. In it, {why}."
                ),
            );
        }
    }

    fn finish(mut self) -> CheckResult {
        self.optional.apply(&mut self.request);
        CheckResult {
            problems: self.problems,
            returns: self.returns,
            request: self.request,
            errors: self.fails.into_keys().collect(),
            streams: self.streams,
        }
    }
}

/// What a step leaves under its name, from the output of one call: a list when it has `each`, with
/// null for an item its `catch` took.
fn whole_output(step: &Step, output: Option<JsonSchema>) -> Option<JsonSchema> {
    if step.each.is_none() {
        return output;
    }
    let holes = step.catch.as_ref().is_some_and(|catch| catch.items);
    Some(output.map_or_else(
        || JsonSchema::kind("array"),
        |mut output| {
            if holes {
                crate::guard::add_null(&mut output);
            }
            JsonSchema::array(output)
        },
    ))
}

/// What one item of a step gives: its node's output, or the inputs `given` to `data/map@1`, which returns
/// them. A step's `output` narrows the node's own (runtime checks both), so it inherits
/// `additionalProperties: false` and any fields it did not restate.
fn item_output(
    step: &Step,
    node_output: Option<JsonSchema>,
    given: JsonSchema,
) -> Option<JsonSchema> {
    let base = match step.node.as_str() {
        MAP_NODE => Some(given),
        _ => node_output,
    };
    match (base, step.output.as_deref().cloned()) {
        (base, None) => base,
        (None, Some(declared)) => Some(declared),
        (Some(base), Some(declared)) => Some(narrow_output(base, declared)),
    }
}

/// What the item before this one answered, which a step with `until` reads under its own name: null
/// for the first.
fn answered_before(step: &Step, shape: Option<&NodeShape>) -> Option<JsonSchema> {
    if step.node == MAP_NODE && step.output.is_none() {
        return None;
    }
    let mut output = item_output(step, shape?.output.clone(), JsonSchema::any())?;
    crate::guard::add_null(&mut output);
    Some(output)
}

fn error_shape() -> JsonSchema {
    let mut props = BTreeMap::new();
    props.insert("code".to_owned(), JsonSchema::kind("string"));
    props.insert("message".to_owned(), JsonSchema::kind("string"));
    props.insert("node".to_owned(), JsonSchema::kind("string"));
    let mut wait = JsonSchema::kind("integer");
    crate::guard::add_null(&mut wait);
    props.insert(crate::error::RETRY_AFTER_MS.to_owned(), wait);
    props.insert("details".to_owned(), JsonSchema::any());
    JsonSchema::object(props, Vec::new()).closed()
}

/// The `request` fields whose schema the trigger declares (`query`, `body`): left open so
/// `params`, `headers`, `cookies`, `ip` and undeclared parts still read as untyped.
fn request_visible_schema(workflow: &Workflow) -> Option<JsonSchema> {
    let trigger = workflow.trigger.as_ref();
    let http = trigger.and_then(|t| t.http.as_ref());
    let mut props = BTreeMap::new();
    if let Some(query) = http.and_then(|h| h.query.as_ref()) {
        props.insert("query".to_owned(), query.clone());
    }
    let of_tool = || trigger?.mcp.as_ref()?.body.as_ref();
    let of_trigger = http.map_or_else(of_tool, |h| h.body.as_ref());
    if let Some(body) = of_trigger.or(workflow.input.as_deref()) {
        props.insert("body".to_owned(), body.clone());
    }
    if http.is_some_and(|h| h.live.is_some()) {
        props.insert("live".to_owned(), live_schema());
    }
    (!props.is_empty()).then(|| JsonSchema::object(props, Vec::new()))
}

/// `${request.live}`: where the client is, which look this is, and whether it is the last.
fn live_schema() -> JsonSchema {
    let mut cursor = JsonSchema::kind("string");
    cursor.schema_type = Some(SchemaType::Multiple(vec![
        "string".to_owned(),
        "null".to_owned(),
    ]));
    let props = BTreeMap::from([
        ("cursor".to_owned(), cursor),
        ("look".to_owned(), JsonSchema::kind("integer")),
        ("last".to_owned(), JsonSchema::kind("boolean")),
    ]);
    let all = props.keys().cloned().collect();
    JsonSchema::object(props, all).closed()
}

/// Narrows `base` (the node's contract output) with `declared` (the step's `output` override).
/// Runtime validates both, so an open `declared` keeps `base`'s closedness and unmentioned fields.
fn narrow_output(base: JsonSchema, declared: JsonSchema) -> JsonSchema {
    use crate::schema::AdditionalProperties;
    if matches!(
        declared.additional_properties,
        Some(AdditionalProperties::Bool(false))
    ) {
        return declared;
    }
    let mut out = declared;
    if matches!(
        base.additional_properties,
        Some(AdditionalProperties::Bool(false))
    ) {
        out.additional_properties = Some(AdditionalProperties::Bool(false));
    }
    if let (Some(base_props), Some(out_props)) = (base.properties, &mut out.properties) {
        for (key, base_prop) in base_props {
            if let Some(declared_prop) = out_props.remove(&key) {
                out_props.insert(key, narrow_output(base_prop, declared_prop));
            } else {
                out_props.insert(key, base_prop);
            }
        }
    }
    if let Some(base_req) = base.required {
        let req = out.required.get_or_insert_with(Vec::new);
        for key in base_req {
            if !req.contains(&key) {
                req.push(key);
            }
        }
    }
    if let (Some(base_items), Some(out_items)) = (base.items, out.items.take()) {
        out.items = Some(Box::new(narrow_output(*base_items, *out_items)));
    }
    out
}

fn auth_principal_schema() -> JsonSchema {
    let mut props = BTreeMap::new();
    props.insert("subject".to_owned(), JsonSchema::kind("string"));
    props.insert("tenantId".to_owned(), JsonSchema::kind("string"));
    props.insert(
        "roles".to_owned(),
        JsonSchema::array(JsonSchema::kind("string")),
    );
    props.insert(
        "scopes".to_owned(),
        JsonSchema::array(JsonSchema::kind("string")),
    );
    props.insert("claims".to_owned(), JsonSchema::kind("object"));
    JsonSchema::object(props, vec!["subject".to_owned()]).closed()
}

/// What `${list.0}` reads. A list that says it may be empty (`"minItems": 0`) may have no such item.
fn item_of(list: &JsonSchema) -> Option<JsonSchema> {
    let item = list.items.as_deref().cloned();
    if list.min_items != Some(0) {
        return item;
    }
    let mut item = item.unwrap_or_default();
    crate::guard::may_be_null(&mut item);
    Some(item)
}

/// How a path is read: what null on the way to it does (BLOK-466).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reading {
    /// In a template: a field of null fails the run.
    Value,
    /// In a condition: a field of null reads as null.
    Condition,
    /// By an `==`/`!=` test, which may also read a step its `if` skipped.
    Presence,
}

/// The roots a template reads past a null of: what a caller or an error may leave out.
const NULL_READS_ON: [&str; 3] = ["request", "auth", "error"];

fn reads_past_null(at: &At, shown: &str, field: &str, walked: &str) -> String {
    format!(
        "{at}: {shown} reads \"{field}\" of ${{{walked}}}, which may be null: the run would fail there. Prove it is there, with an \"if\" (${{{walked}}} != null) or a \"fail\" before it (\"if\": \"${{{walked}}} == null\")."
    )
}

fn no_such_field<'a>(
    at: &At,
    walked: &str,
    field: &str,
    keys: impl Iterator<Item = &'a String>,
) -> String {
    let keys: Vec<&str> = keys.map(String::as_str).collect();
    if keys.is_empty() {
        return format!("{at}: \"{walked}\" has no field \"{field}\".");
    }
    format!(
        "{at}: \"{walked}\" has no field \"{field}\". It has: {}.",
        keys.join(", ")
    )
}

fn is_numeric_kind(kind: Option<&str>) -> bool {
    matches!(kind, None | Some("integer" | "number"))
}

fn fits(from: Option<&JsonSchema>, into: Option<&JsonSchema>) -> bool {
    let (Some(a), Some(b)) = (
        from.and_then(JsonSchema::single_type),
        into.and_then(JsonSchema::single_type),
    ) else {
        return true;
    };
    a == b || (a == "integer" && b == "number")
}

fn misfit(
    from: Option<&JsonSchema>,
    into: Option<&JsonSchema>,
    where_path: &str,
) -> Option<String> {
    let (from, into) = (from?, into?);
    let (have, want) = (from.kinds()?, into.kinds()?);
    let wrong: Vec<&str> = have
        .iter()
        .copied()
        .filter(|kind| !(want.contains(kind) || *kind == "integer" && want.contains(&"number")))
        .collect();
    if !wrong.is_empty() {
        let it = if where_path.is_empty() {
            "it"
        } else {
            where_path
        };
        return Some(if wrong == ["null"] && have.len() > 1 {
            format!("{it} may be null, and {} is needed", want.join(" or "))
        } else {
            format!(
                "{it} is {}, and {} is needed",
                have.join(" or "),
                want.join(" or ")
            )
        });
    }
    if let (Some(src), Some(dst)) = (from.as_kind("object"), into.as_kind("object"))
        && let Some(why) = misfit_fields(src, dst, where_path)
    {
        return Some(why);
    }
    if let (Some(src), Some(dst)) = (from.as_kind("array"), into.as_kind("array"))
        && let (Some(s_items), Some(d_items)) = (&src.items, &dst.items)
    {
        return misfit(Some(s_items), Some(d_items), &format!("{where_path}[]"));
    }
    None
}

/// Effects a credential check or a channel rule may have: it runs on every call, before the run and outside its
/// journal, so it changes nothing that must not be lost or repeated.
const VERIFY_EFFECTS: [&str; 5] = [
    crate::DB_READ,
    crate::DB_TOUCH,
    crate::KV_READ,
    "http.read",
    "network.read",
];

/// Why a node cannot be an access rule (blok.json `access`), if it cannot: it only reads. What it
/// takes and returns is checked at each route, where it is a step.
pub fn unfit_access_rule(shape: &NodeShape) -> Option<String> {
    unfit_guard(shape, &BTreeMap::new(), "an access rule")
}

/// Why a node cannot decide who uses a realtime channel (blok.json `realtime.authorize`), if it
/// cannot.
pub fn unfit_channel_rule(shape: &NodeShape) -> Option<String> {
    let caller = auth_principal_schema();
    let given = JsonSchema::object(
        BTreeMap::from([
            ("channel".to_owned(), JsonSchema::kind("string")),
            ("caller".to_owned(), caller),
        ]),
        vec!["channel".to_owned(), "caller".to_owned()],
    )
    .closed();
    if let Some(why) = misfit(Some(&given), shape.input.as_ref(), "") {
        return Some(format!(
            "is called with {{ channel, caller }}, and its input does not take that: {why}"
        ));
    }
    let answers = |key: &str| {
        shape.output.as_ref().is_some_and(|out| {
            out.required.iter().flatten().any(|name| name == key)
                && out
                    .properties
                    .as_ref()
                    .and_then(|p| p.get(key))
                    .and_then(JsonSchema::single_type)
                    == Some("boolean")
        })
    };
    if !(answers("read") && answers("write")) {
        return Some("must return a required \"read\" and \"write\" (boolean)".to_owned());
    }
    unfit_guard(shape, &BTreeMap::new(), "a channel rule")
}

/// Why the input of an `auth.verify` node does not take what the host gives it: the credential
/// and, when the trigger asks for them, the caller's `ip` and the `headers` the request may carry.
fn unfit_input(shape: &NodeShape, verifier: &Verifier) -> Option<String> {
    let headers = &verifier.headers;
    if let Some(name) = headers.iter().find(|name| !crate::response::is_token(name)) {
        return Some(format!("reads \"{name}\", which is not a header name"));
    }
    // A request may carry none of them, or all: the input must take both.
    let all: Vec<String> = headers.iter().map(|h| h.to_ascii_lowercase()).collect();
    [Vec::new(), all.clone()].into_iter().find_map(|carried| {
        let texts = |names: &[String]| {
            let text = |name: &String| (name.clone(), JsonSchema::kind("string"));
            names.iter().map(text).collect::<BTreeMap<_, _>>()
        };
        let mut given = texts(&["credential".to_owned()]);
        if verifier.ip {
            given.insert("ip".to_owned(), JsonSchema::kind("string"));
        }
        if !all.is_empty() {
            let named = JsonSchema::object(texts(&all), carried).closed();
            given.insert("headers".to_owned(), named);
        }
        let names: Vec<String> = given.keys().cloned().collect();
        let listed = names.join(", ");
        let given = JsonSchema::object(given, names).closed();
        let why = misfit(Some(&given), shape.input.as_ref(), "")?;
        Some(format!(
            "is called with {{ {listed} }}, and its input does not take that: {why}"
        ))
    })
}

/// Why a node cannot be an `auth.verify`, if it cannot.
pub fn unfit_verifier(shape: &NodeShape, verifier: &Verifier) -> Option<String> {
    let connect = &verifier.connect;
    if let Some((handle, req)) = shape
        .connections
        .iter()
        .find(|(handle, req)| !req.optional && !connect.contains_key(*handle))
    {
        let provider = &req.provider;
        return Some(format!(
            "needs the connection \"{handle}\" (provider \"{provider}\"). Bind it with \"verify\": {{ \"node\": \"..\", \"connect\": {{ \"{handle}\": \"<name>\" }} }}"
        ));
    }
    if let Some(handle) = connect
        .keys()
        .find(|handle| !shape.connections.contains_key(*handle))
    {
        return Some(format!(
            "has no connection \"{handle}\" to bind; its contract names what it takes"
        ));
    }
    if let Some(why) = unfit_input(shape, verifier) {
        return Some(why);
    }
    let subject = shape.output.as_ref().is_some_and(|out| {
        out.required.iter().flatten().any(|key| key == "subject")
            && out
                .properties
                .as_ref()
                .and_then(|p| p.get("subject"))
                .and_then(JsonSchema::single_type)
                == Some("string")
    });
    if !subject {
        return Some("must return a required \"subject\" (string), the caller it found".to_owned());
    }
    unfit_guard(shape, connect, "a credential check")
}

/// Why a node cannot run before any run, whatever it answers, if it cannot.
fn unfit_guard(shape: &NodeShape, bound: &BTreeMap<String, String>, what: &str) -> Option<String> {
    if let Some(handle) = shape
        .connections
        .iter()
        .find(|(handle, c)| !c.optional && !bound.contains_key(*handle))
    {
        return Some(format!(
            "needs the connection \"{}\", which {what} cannot bind",
            handle.0
        ));
    }
    shape
        .effects
        .iter()
        .find(|effect| !VERIFY_EFFECTS.contains(&effect.as_str()))
        .map(|effect| {
            format!(
                "declares the effect \"{effect}\"; {what} may only read ({})",
                VERIFY_EFFECTS.join(", ")
            )
        })
}

/// The first field of `src` that does not fit `dst`'s, is missing from it or is not taken by it.
fn misfit_fields(src: &JsonSchema, dst: &JsonSchema, where_path: &str) -> Option<String> {
    let (s_props, d_props) = (src.properties.as_ref()?, dst.properties.as_ref()?);
    let it = if where_path.is_empty() {
        "it"
    } else {
        where_path
    };
    for (key, wanted) in d_props {
        let path = if where_path.is_empty() {
            key.clone()
        } else {
            format!("{where_path}.{key}")
        };
        let needed = dst.required.as_ref().is_some_and(|r| r.contains(key));
        let Some(src_field) = s_props.get(key) else {
            if needed && src.is_closed() {
                return Some(format!("{it} has no \"{key}\""));
            }
            continue;
        };
        if needed && !src.required.as_ref().is_some_and(|r| r.contains(key)) {
            return Some(format!("{path} may be missing"));
        }
        if let Some(deeper) = misfit(Some(src_field), Some(wanted), &path) {
            return Some(deeper);
        }
    }
    refused_field(src, dst).map(|extra| format!("{it} has \"{extra}\", which is not taken there"))
}

/// A field `src` always has and the closed `dst` does not take: the call would fail each time.
fn refused_field<'a>(src: &'a JsonSchema, dst: &JsonSchema) -> Option<&'a String> {
    let known = dst.properties.as_ref()?;
    if !dst.is_closed() || dst.any_of.is_some() || dst.one_of.is_some() || dst.all_of.is_some() {
        return None;
    }
    src.required
        .iter()
        .flatten()
        .find(|key| !known.contains_key(*key))
}

fn literal_shape(value: &Value) -> JsonSchema {
    JsonSchema::kind(json_kind_name(value))
}

fn written_shape(value: &Value) -> JsonSchema {
    match value {
        Value::Array(items) => items.first().map_or_else(
            || JsonSchema::kind("array"),
            |first| JsonSchema::array(written_shape(first)),
        ),
        Value::Object(map) => {
            let mut props = BTreeMap::new();
            let mut req = Vec::new();
            for (k, v) in map {
                props.insert(k.clone(), written_shape(v));
                req.push(k.clone());
            }
            JsonSchema::object(props, req).closed()
        }
        other => literal_shape(other),
    }
}

fn merge_schema_details(target: &mut JsonSchema, from: &JsonSchema) {
    if target.description.is_none() {
        target.description.clone_from(&from.description);
    }
    if target.default.is_none() {
        target.default.clone_from(&from.default);
    }
    if target.format.is_none() {
        target.format.clone_from(&from.format);
    }
    if target.pattern.is_none() {
        target.pattern.clone_from(&from.pattern);
    }
    if target.minimum.is_none()
        && from
            .minimum
            .is_some_and(|v| v.abs() < 9_007_199_254_740_991.0)
    {
        target.minimum = from.minimum;
    }
    if target.maximum.is_none()
        && from
            .maximum
            .is_some_and(|v| v.abs() < 9_007_199_254_740_991.0)
    {
        target.maximum = from.maximum;
    }
    if target.enum_values.is_none() {
        target.enum_values.clone_from(&from.enum_values);
    }
    if target.items.is_none() {
        target.items.clone_from(&from.items);
    }
    if let Some(from_props) = &from.properties {
        let props = target.properties.get_or_insert_with(BTreeMap::new);
        for (k, v) in from_props {
            props.entry(k.clone()).or_insert_with(|| v.clone());
        }
        if let Some(from_req) = &from.required {
            let req = target.required.get_or_insert_with(Vec::new);
            for key in from_req {
                if !req.contains(key) {
                    req.push(key.clone());
                }
            }
        }
    }
}
