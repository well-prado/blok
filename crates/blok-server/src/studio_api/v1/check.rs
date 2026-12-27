//! `POST /__blok/api/v1/check`: what `blokctl check` would say of a workflow while somebody still
//! writes it (BLOK-443). Nothing is written, and the app that runs is not built again: only the
//! draft and the workflows that call it are checked, on the nodes the app has.

use std::collections::BTreeSet;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use blok_domain::{BlokError, ErrorCategory, Problem, Workflow};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::studio_api::StudioState;
use crate::studio_api::shelf::Draft;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Ask {
    /// Where the workflow is, or will be: `workflows/v1/orders/create/create.json`.
    file: String,
    /// What the file would hold.
    text: String,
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

/// What the route answers for `text` as the project's `file`.
pub(super) fn text(state: &StudioState, file: &str, text: &str) -> Value {
    let (file, text) = (file.to_owned(), text.to_owned());
    check(state, &Ask { file, text })
}

fn check(state: &StudioState, ask: &Ask) -> Value {
    let known = known(state);
    let read = state
        .shelf
        .as_ref()
        .map(|shelf| shelf.draft(&ask.file, &ask.text, &known));
    let (id, problems) = match read {
        Some(Ok(draft)) => (Some(draft.id.clone()), of_draft(state, &draft)),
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

pub(super) fn edited(state: &StudioState, draft: &Draft) -> Edited {
    // The id is made from the file and the version: an edit of the version leaves the old one.
    let was = state.workflow_sources.iter();
    let was = was
        .filter(|(_, source)| source.file == draft.source.file)
        .map(|(id, _)| id.clone());
    let mut changed: BTreeSet<String> = was.collect();
    let taken =
        !changed.contains(&draft.id) && state.workflows.iter().any(|(id, _)| *id == draft.id);
    let mut workflows: Vec<(String, Workflow)> = state.workflows.to_vec();
    let slot = workflows.iter().position(|(id, _)| changed.contains(id));
    let id = draft.id.clone();
    changed.insert(id.clone());
    match slot {
        Some(slot) => workflows[slot] = (id, draft.workflow.clone()),
        None => workflows.push((id, draft.workflow.clone())),
    }
    Edited {
        workflows,
        changed,
        taken,
    }
}

/// The problems of the draft, and those it makes in the workflows that call it.
pub(super) fn of_draft(state: &StudioState, draft: &Draft) -> Vec<Problem> {
    let Edited {
        workflows,
        changed,
        taken,
    } = edited(state, draft);
    let id = draft.id.clone();
    let mut problems = Vec::new();
    if taken {
        let line = format!("{id}: another workflow file is {id} too. Change the file's name.");
        let hint = "Change the file's name.";
        problems.push(Problem::new("already-taken", hint, line).placed(&workflows));
    }
    problems.extend(
        state
            .engine
            .recheck(&workflows, &changed, &state.shapes)
            .problems,
    );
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
