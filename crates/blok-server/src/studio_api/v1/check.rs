//! `POST /__blok/api/v1/check`: what `blokctl check` would say of a workflow while somebody still
//! writes it (BLOK-443). Nothing is written, and the app that runs is not built again: only the
//! draft and the workflows that call it are checked, on the nodes the app has.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use blok_domain::{BlokError, ErrorCategory, Problem, Workflow};
use blok_engine::Engine;
use serde::Deserialize;
use serde_json::{Value, json};

use super::links::each_step;
use crate::studio_api::StudioState;
use crate::studio_api::shelf::Draft;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Ask {
    /// Where the workflow is, or will be: `workflows/v1/orders/create/create.json`.
    file: String,
    /// What the file would hold.
    text: String,
    /// Queries that are written with it and not saved yet: the text of each, by its name.
    #[serde(default)]
    queries: Queries,
}

/// The text of queries, by name (`orders/one` for `queries/orders/one.sql`).
pub(super) type Queries = BTreeMap<String, String>;

/// The app's engine, with the queries that are not saved yet in it.
pub(super) fn with_queries(
    state: &StudioState,
    queries: &Queries,
) -> Result<Arc<Engine>, Vec<Problem>> {
    if queries.is_empty() {
        return Ok(Arc::clone(&state.engine));
    }
    state.engine.with_queries(queries).map(Arc::new)
}

pub(super) async fn draft(
    State(state): State<StudioState>,
    Json(ask): Json<Ask>,
) -> (StatusCode, Json<Value>) {
    let refused = |status, error, message: &str| {
        let body = json!({ "error": error, "message": message });
        (status, Json(body))
    };
    if state.shelf.is_none() {
        let message = "This app does not know its project's folder, so it cannot read a draft.";
        return refused(StatusCode::NOT_IMPLEMENTED, "no_project", message);
    }
    let checked = tokio::task::spawn_blocking(move || check(&state, &ask)).await;
    match checked {
        Ok(body) => (StatusCode::OK, Json(body)),
        Err(_) => refused(
            StatusCode::INTERNAL_SERVER_ERROR,
            "check_failed",
            "The check of the draft stopped halfway.",
        ),
    }
}

fn check(state: &StudioState, ask: &Ask) -> Value {
    let known = known(state);
    let read = state
        .shelf
        .as_ref()
        .map(|shelf| shelf.draft(&ask.file, &ask.text, &known));
    let (id, problems) = match read {
        Some(Ok(draft)) => {
            let problems = match with_queries(state, &ask.queries) {
                Ok(engine) => of_draft(state, &engine, &draft, &ask.queries),
                Err(problems) => problems,
            };
            (Some(draft.id.clone()), problems)
        }
        Some(Err(err)) => (None, vec![unreadable(&ask.file, &err)]),
        None => (None, Vec::new()),
    };
    let ok = problems.iter().all(|p| !p.is_error());
    json!({ "ok": ok, "workflow": id, "problems": problems })
}

/// The ids a draft may name.
pub(super) fn known(state: &StudioState) -> Vec<String> {
    let nodes = state.contracts.iter().map(|contract| contract.id.clone());
    let loaded = state.workflows.iter().map(|(id, _)| id.clone());
    nodes.chain(loaded).collect()
}

fn unreadable(file: &str, err: &BlokError) -> Problem {
    let hint = match err.category {
        ErrorCategory::Configuration => "Fix it in the file or in blok.json.",
        _ => "Fix the file.",
    };
    let mut problem = Problem::new("unreadable-file", hint, err.message.clone());
    problem.file = Some(file.to_owned());
    problem
}

/// The app's workflows with a draft among them.
pub(super) struct Edited {
    pub workflows: Vec<(String, Workflow)>,
    /// The ids the draft adds, changes or takes away.
    pub changed: BTreeSet<String>,
    /// Another file has the draft's id.
    taken: bool,
}

pub(super) fn edited(state: &StudioState, draft: &Draft, queries: &Queries) -> Edited {
    // The id is made from the file and the version: an edit of the version leaves the old one.
    let was = state.workflow_sources.iter();
    let was = was
        .filter(|(_, source)| source.file == draft.source.file)
        .map(|(id, _)| id.clone());
    let mut changed: BTreeSet<String> = was.collect();
    let taken =
        !changed.contains(&draft.id) && state.workflows.iter().any(|(id, _)| *id == draft.id);
    let mut workflows: Vec<(String, Workflow)> = state.workflows.to_vec();
    let runs = |workflow: &Workflow| {
        let mut found = false;
        each_step(&workflow.steps, "/steps", &mut |step, _| {
            let mut inputs = step.inputs.iter();
            found |= inputs.any(|(name, value)| {
                name == "query" && value.as_str().is_some_and(|q| queries.contains_key(q))
            });
        });
        found
    };
    let slot = workflows.iter().position(|(id, _)| changed.contains(id));
    let id = draft.id.clone();
    changed.insert(id.clone());
    match slot {
        Some(slot) => workflows[slot] = (id, draft.workflow.clone()),
        None => workflows.push((id, draft.workflow.clone())),
    }
    // Whoever runs a query that changed is checked again too.
    let others = workflows.iter().filter(|(_, workflow)| runs(workflow));
    changed.extend(others.map(|(id, _)| id.clone()));
    Edited {
        workflows,
        changed,
        taken,
    }
}

/// The problems of the draft, and those it makes in the workflows that call it.
pub(super) fn of_draft(
    state: &StudioState,
    engine: &Engine,
    draft: &Draft,
    queries: &Queries,
) -> Vec<Problem> {
    let Edited {
        workflows,
        changed,
        taken,
    } = edited(state, draft, queries);
    let id = draft.id.clone();
    let mut problems = Vec::new();
    if taken {
        let line = format!("{id}: another workflow file is {id} too. Change the file's name.");
        let hint = "Change the file's name.";
        problems.push(Problem::new("already-taken", hint, line).placed(&workflows));
    }
    problems.extend(engine.recheck(&workflows, &changed, &state.shapes).problems);
    if let Some(accepted) = &draft.accepts {
        let found = state.engine.verify(&id, &workflows);
        let found = found
            .iter()
            .filter(|f| !accepted.iter().any(|rule| rule == f.rule))
            .map(|f| f.problem(&workflows));
        problems.extend(found.map(|p| if draft.strict { p.error() } else { p }));
    }
    let redactor = state.engine.redactor();
    problems.extend(blok_engine::hidden_tags(&id, &draft.workflow, redactor));
    for problem in &mut problems {
        let source = match &problem.workflow {
            Some(of) if *of == id => Some(&draft.source),
            Some(of) => state.workflow_sources.get(of),
            None => None,
        };
        if let Some(source) = source {
            source.locate(problem);
        }
    }
    problems
}
