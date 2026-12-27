//! `POST /__blok/api/v1/check`: what `blokctl check` would say of a workflow while somebody still
//! writes it (BLOK-443). Nothing is written, and the app that runs is not built again: only the
//! draft and the workflows that call it are checked, on the nodes the app has.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use blok_domain::{BlokError, ErrorCategory, Problem, Workflow};
use blok_engine::releases::once_read;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::studio_api::shelf::Draft;
use crate::studio_api::{StudioState, WorkflowSources};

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
    let (id, problems) = look(state, &ask.file, &ask.text);
    let ok = problems.iter().all(|p| !p.is_error());
    json!({ "ok": ok, "workflow": id, "problems": problems })
}

/// What the changed workflows may take once read, together: 500 of 20 steps.
const TOGETHER_MOST: usize = 48 * 1024 * 1024;

/// The problems of all of `files` together, each with what it would hold, or nothing when it goes:
/// one of them may call another that the app does not have yet.
pub(super) fn problems(mut state: StudioState, files: &[(String, Option<String>)]) -> Vec<Problem> {
    let Some(shelf) = state.shelf.clone() else {
        return Vec::new();
    };
    let texts = files.iter().filter_map(|(_, text)| text.as_deref());
    if texts.map(once_read).sum::<usize>() > TOGETHER_MOST {
        let hint = "Publish by pull request, where the repository's own tests check them.";
        let why = "The workflows that changed are too large to check together.";
        return vec![Problem::new("too-many-changes", hint, why.to_owned())];
    }
    let mut sources = (*state.workflow_sources).clone();
    let mut workflows = state.workflows.to_vec();
    let theirs = |id: &String, sources: &WorkflowSources| {
        let file = sources.get(id).map(|source| &source.file);
        file.is_some_and(|file| files.iter().any(|(changed, _)| changed == file))
    };
    workflows.retain(|(id, _)| !theirs(id, &sources));
    let mut known = known(&state);
    let mut found = Vec::new();
    let mut drafts = Vec::new();
    // Once for their ids, and again when each may name the others.
    for last in [false, true] {
        for (file, text) in files {
            let Some(text) = text else { continue };
            match shelf.draft(file, text, &known) {
                Ok(draft) if last => drafts.push(draft),
                Ok(draft) => known.push(draft.id),
                Err(err) if last => found.push(unreadable(file, &err)),
                Err(_) => {}
            }
        }
    }
    sources.retain(|_, source| !files.iter().any(|(file, _)| *file == source.file));
    for draft in &drafts {
        sources.insert(draft.id.clone(), draft.source.clone());
        workflows.push((draft.id.clone(), draft.workflow.clone()));
    }
    let mut changed: BTreeSet<String> = drafts.iter().map(|draft| draft.id.clone()).collect();
    let gone = state.workflows.iter().map(|(id, _)| id);
    changed.extend(gone.filter(|id| !sources.contains_key(*id)).cloned());
    state.workflow_sources = Arc::new(sources);
    let edited = Edited {
        workflows,
        changed,
        taken: false,
    };
    found.extend(of_edited(
        &state,
        &drafts.iter().collect::<Vec<_>>(),
        &edited,
    ));
    found
}

/// The id a draft would have, and its problems.
fn look(state: &StudioState, file: &str, text: &str) -> (Option<String>, Vec<Problem>) {
    let known = known(state);
    let shelf = state.shelf.as_ref();
    match shelf.map(|shelf| shelf.draft(file, text, &known)) {
        Some(Ok(draft)) => (Some(draft.id.clone()), of_draft(state, &draft)),
        Some(Err(err)) => (None, vec![unreadable(file, &err)]),
        None => (None, Vec::new()),
    }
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
    of_edited(state, &[draft], &edited(state, draft))
}

/// The problems of `drafts`, which are in `edited`, and those they make in the ones that call them.
fn of_edited(state: &StudioState, drafts: &[&Draft], edited: &Edited) -> Vec<Problem> {
    let Edited {
        workflows,
        changed,
        taken,
    } = edited;
    let checked = state.engine.recheck(workflows, changed, &state.shapes);
    let mut problems = Vec::new();
    for draft in drafts {
        let id = &draft.id;
        let twice = workflows.iter().filter(|(other, _)| other == id).count() > 1;
        if *taken || twice {
            let line = format!("{id}: another workflow file is {id} too. Change the file's name.");
            let hint = "Change the file's name.";
            problems.push(Problem::new("already-taken", hint, line).placed(workflows));
        }
    }
    problems.extend(checked.problems);
    for draft in drafts {
        if let Some(accepted) = &draft.accepts {
            let found = state.engine.verify(&draft.id, workflows);
            let found = found
                .iter()
                .filter(|f| !accepted.iter().any(|rule| rule == f.rule))
                .map(|f| f.problem(workflows));
            problems.extend(found.map(|p| if draft.strict { p.error() } else { p }));
        }
        let redactor = state.engine.redactor();
        problems.extend(blok_engine::hidden_tags(
            &draft.id,
            &draft.workflow,
            redactor,
        ));
    }
    for problem in &mut problems {
        let Some(of) = &problem.workflow else {
            continue;
        };
        let ours = drafts.iter().find(|draft| draft.id == *of);
        let source = ours.map(|draft| &draft.source);
        if let Some(source) = source.or_else(|| state.workflow_sources.get(of)) {
            source.locate(problem);
        }
    }
    problems
}
