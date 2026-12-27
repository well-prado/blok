//! `GET /__blok/api/v1/workflows` and `/workflows/:id`: a workflow as Studio draws it, with the
//! file and the lines each block is written on.

use std::collections::BTreeSet;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use blok_domain::{Branch, Entry, Step, Workflow, pointer_in_file};
use blok_engine::Pause;
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::links;
use crate::studio_api::{StudioState, WorkflowSource};

pub(super) async fn list(State(state): State<StudioState>) -> Json<Value> {
    let paused = paused(&state).await;
    let workflows: Vec<Value> = state
        .workflows
        .iter()
        .map(|(id, workflow)| Value::Object(about(&state, &paused, id, workflow)))
        .collect();
    Json(json!({ "workflows": workflows }))
}

pub(super) async fn get_workflow(
    State(state): State<StudioState>,
    Path(id): Path<String>,
) -> (StatusCode, Json<Value>) {
    let Some((id, workflow)) = state.workflows.iter().find(|(known, _)| *known == id) else {
        let message = format!("No workflow \"{id}\" is loaded.");
        let body = json!({ "error": "workflow_not_found", "message": message });
        return (StatusCode::NOT_FOUND, Json(body));
    };
    let ours = links::of(&state.workflows)
        .into_iter()
        .filter(|link| link.touches(id))
        .collect::<Vec<_>>();
    let paused = paused(&state).await;
    let body = json!({
        "workflow": about(&state, &paused, id, workflow),
        "definition": workflow,
        "entries": entries(&state, id, workflow),
        "links": ours,
    });
    (StatusCode::OK, Json(body))
}

/// Every workflow and what ties it to the others.
pub(super) async fn map(State(state): State<StudioState>) -> Json<Value> {
    let paused = paused(&state).await;
    let workflows: Vec<Value> = state
        .workflows
        .iter()
        .map(|(id, workflow)| Value::Object(about(&state, &paused, id, workflow)))
        .collect();
    Json(json!({ "workflows": workflows, "links": links::of(&state.workflows) }))
}

/// The paused workflows. A database that does not answer must not hide the workflows themselves.
async fn paused(state: &StudioState) -> Vec<Pause> {
    state.engine.paused().await.unwrap_or_default()
}

/// What a small drawing of a workflow takes, of one the app has or could have: its name, what starts
/// it and its blocks.
pub(crate) fn drawn(id: &str, workflow: &Workflow) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("id".into(), json!(id));
    out.insert("name".into(), json!(workflow.name));
    out.insert("description".into(), json!(workflow.description));
    out.insert("version".into(), json!(workflow.version));
    let trigger = serde_json::to_value(&workflow.trigger).unwrap_or_default();
    let kinds: Vec<Value> = trigger
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, trigger)| !trigger.is_null())
        .map(|(kind, trigger)| json!({ "kind": kind, "of": starts(kind, trigger) }))
        .collect();
    out.insert("triggers".into(), json!(kinds));
    out.insert("shape".into(), json!(shape(&workflow.steps)));
    out
}

/// What a list shows of a workflow. `file` and what comes of it are missing when no file is known,
/// as for a workflow compiled into a Rust program.
fn about(
    state: &StudioState,
    paused: &[Pause],
    id: &str,
    workflow: &Workflow,
) -> Map<String, Value> {
    let mut out = drawn(id, workflow);
    if let Some(pause) = paused.iter().find(|pause| pause.workflow == id) {
        let why = json!({ "by": pause.by, "reason": pause.reason, "sinceMs": pause.since_ms });
        out.insert("paused".into(), why);
    }
    if let Some(source) = state.workflow_sources.get(id) {
        out.insert("file".into(), json!(source.file));
        out.insert("language".into(), json!(source.language));
        out.insert("hash".into(), json!(source.hash));
        // Rust and TypeScript are written in the person's editor; Studio reads them.
        out.insert("editable".into(), json!(source.language == "json"));
    }
    out
}

/// The blocks in order, one letter each, for the small drawing of a list: `b` a step, `s` a step
/// with `each`, `w` a wait, `t` a transaction, `p` a parallel, `f` a `fail`, `d` a decision, which
/// is followed by its first branch.
fn shape(entries: &[Entry]) -> String {
    let mut out = String::new();
    for entry in entries {
        match entry {
            Entry::Step(step) if step.each.is_some() => out.push('s'),
            Entry::Step(_) => out.push('b'),
            Entry::Wait(_) => out.push('w'),
            Entry::Fail(_) => out.push('f'),
            Entry::Parallel { .. } => out.push('p'),
            Entry::Transaction(_) => out.push('t'),
            Entry::Conditions { conditions } => {
                out.push('d');
                if let Some(Branch::If { steps, .. } | Branch::Else { steps }) = conditions.first()
                {
                    out.push_str(&shape(steps));
                }
            }
        }
    }
    out
}

/// The paths of the waits of the workflow `id`, as it is now.
pub(super) fn waits(state: &StudioState, id: &str) -> BTreeSet<String> {
    let workflow = state.workflows.iter().find(|(known, _)| known == id);
    let mut found = BTreeSet::new();
    if let Some((id, workflow)) = workflow {
        waits_in(entries(state, id, workflow), &mut found);
    }
    found
}

fn waits_in(blocks: Vec<Block>, found: &mut BTreeSet<String>) {
    for block in blocks {
        if block.kind == "wait" {
            found.extend(block.path);
        }
        waits_in(block.entries, found);
        waits_in(block.on_error, found);
        for branch in block.branches {
            waits_in(branch.entries, found);
        }
    }
}

/// What starts the workflow, in a few words: `POST /orders`, `0 9 * * *`, `emails`.
pub(super) fn starts(kind: &str, trigger: &Value) -> Value {
    let text = |key: &str| trigger[key].as_str().unwrap_or_default().to_owned();
    match kind {
        "http" => json!(format!("{} {}", text("method"), text("path"))),
        "cron" => trigger["schedule"].clone(),
        "channel" => trigger["on"].clone(),
        "runs" => trigger["workflows"].clone(),
        "mcp" => trigger["tool"].clone(),
        _ => trigger["name"].clone(),
    }
}

/// One block of the canvas.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Block {
    /// Its JSON pointer in `definition`: its name on the canvas, as two branches may hold steps
    /// of one name.
    at: String,
    /// `step`, `wait`, `fail`, `conditions`, `parallel` or `transaction`.
    kind: &'static str,
    /// What `path` says of it in a run; an `each` step adds `[0]`, `[1]`, ...
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    node: Option<String>,
    /// The workflow the step calls.
    #[serde(skip_serializing_if = "Option::is_none")]
    calls: Option<String>,
    /// Turned off: no run enters it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    off: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    lines: Option<LineSpan>,
    /// BLOK put it there for the trigger's access rule; it is not in the file.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    from_access_rule: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    branches: Vec<BranchView>,
    /// What a `parallel` or a `transaction` holds.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    entries: Vec<Self>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    on_error: Vec<Self>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    undo: Vec<Self>,
}

#[derive(Debug, Serialize)]
struct LineSpan {
    first: u32,
    last: u32,
}

#[derive(Debug, Serialize)]
struct BranchView {
    at: String,
    /// Absent on the `else`.
    #[serde(rename = "if", skip_serializing_if = "Option::is_none")]
    condition: Option<String>,
    entries: Vec<Block>,
}

struct Walk<'a> {
    state: &'a StudioState,
    source: Option<&'a WorkflowSource>,
    /// Whether a block in a `parallel` takes its branch's position in its step keys.
    branch_keys: bool,
}

fn entries(state: &StudioState, id: &str, workflow: &Workflow) -> Vec<Block> {
    let walk = Walk {
        state,
        source: state.workflow_sources.get(id),
        branch_keys: state.engine.plan(id).is_some_and(|plan| plan.branch_keys()),
    };
    walk.list(&workflow.steps, "/steps", "")
}

impl Walk<'_> {
    fn list(&self, entries: &[Entry], at: &str, prefix: &str) -> Vec<Block> {
        let each = entries.iter().enumerate();
        each.map(|(idx, entry)| self.block(entry, idx, &format!("{at}/{idx}"), prefix))
            .collect()
    }

    /// The step keys are the engine's, as in `steps.rs`: a block adds its kind and position.
    fn block(&self, entry: &Entry, idx: usize, at: &str, prefix: &str) -> Block {
        let inside = |kind: &str| join(prefix, &format!("{kind}{idx}"));
        let mut block = self.bare(at);
        match entry {
            Entry::Step(step) => self.step(step, at, prefix, &mut block),
            Entry::Wait(wait) => {
                block.kind = "wait";
                let name = wait.name.clone().unwrap_or_else(|| format!("__wait:{idx}"));
                block.path = Some(join(prefix, &name));
            }
            Entry::Fail(_) => block.kind = "fail",
            Entry::Conditions { conditions } => {
                block.kind = "conditions";
                let of = |(index, branch)| self.branch(branch, index, at, &inside("c"));
                block.branches = conditions.iter().enumerate().map(of).collect();
            }
            Entry::Parallel { parallel } => {
                block.kind = "parallel";
                let inside = inside("p");
                let of = |(branch, one): (usize, &Entry)| {
                    let positioned = self.branch_keys || matches!(one, Entry::Wait(_));
                    let idx = if positioned { branch } else { 0 };
                    self.block(one, idx, &format!("{at}/parallel/{branch}"), &inside)
                };
                block.entries = parallel.iter().enumerate().map(of).collect();
            }
            Entry::Transaction(tx) => {
                block.kind = "transaction";
                block.entries = self.list(&tx.steps, &format!("{at}/steps"), &inside("t"));
            }
        }
        block
    }

    fn step(&self, step: &Step, at: &str, prefix: &str, block: &mut Block) {
        block.path = Some(join(prefix, &step.name));
        block.node = Some(step.node.clone());
        block.off = step.off;
        let called = self.state.workflows.iter().any(|(id, _)| *id == step.node);
        block.calls = called.then(|| step.node.clone());
        if let Some(on_error) = &step.on_error {
            block.on_error = self.list(on_error, &format!("{at}/onError"), prefix);
        }
        if let Some(undo) = &step.undo {
            // An undo's keys say the step alone, whatever block the step is in.
            let inside = format!("undo:{}", step.name);
            block.undo = self.list(undo, &format!("{at}/undo"), &inside);
        }
    }

    fn branch(&self, branch: &Branch, index: usize, at: &str, inside: &str) -> BranchView {
        let at = format!("{at}/conditions/{index}");
        let (condition, steps, key) = match branch {
            Branch::If { condition, steps } => (Some(condition.clone()), steps, "steps"),
            Branch::Else { steps } => (None, steps, "else"),
        };
        let entries = self.list(steps, &format!("{at}/{key}"), inside);
        BranchView {
            at,
            condition,
            entries,
        }
    }

    fn bare(&self, at: &str) -> Block {
        let added = self.source.map_or(0, |source| source.added);
        let in_file = pointer_in_file(at, added);
        let lines = self
            .source
            .zip(in_file.as_ref())
            .and_then(|(source, at)| source.lines.get(at));
        Block {
            at: at.to_owned(),
            kind: "step",
            path: None,
            node: None,
            calls: None,
            off: false,
            lines: lines.map(|(first, last)| LineSpan {
                first: *first,
                last: *last,
            }),
            from_access_rule: in_file.is_none(),
            branches: Vec::new(),
            entries: Vec::new(),
            on_error: Vec::new(),
            undo: Vec::new(),
        }
    }
}

fn join(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}:{name}")
    }
}
