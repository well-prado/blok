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
use blok_engine::releases::once_read;
use serde::Deserialize;
use serde_json::{Value, json};

use super::links::each_step;
use crate::studio_api::shelf::Draft;
use crate::studio_api::{StudioState, WorkflowSources};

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

/// What the route answers for `text` as the project's `file`.
pub(super) fn text(state: &StudioState, file: &str, text: &str) -> Value {
    let (file, text) = (file.to_owned(), text.to_owned());
    let queries = Queries::new();
    check(
        state,
        &Ask {
            file,
            text,
            queries,
        },
    )
}

fn check(state: &StudioState, ask: &Ask) -> Value {
    let known = known(state);
    let shelf = state.shelf.as_ref();
    let read = shelf.map(|shelf| shelf.draft(&ask.file, &ask.text, &known));
    let (id, problems) = match read {
        Some(Ok(draft)) => {
            let mut queries = saved_queries(state);
            queries.extend(ask.queries.clone());
            let problems = match with_queries(state, &queries) {
                Ok(engine) => of_draft(state, &engine, &draft, &ask.queries),
                Err(problems) => problems,
            };
            (Some(draft.id), problems)
        }
        Some(Err(err)) => (None, vec![unreadable(&ask.file, &err)]),
        None => (None, Vec::new()),
    };
    let ok = problems.iter().all(|p| !p.is_error());
    json!({ "ok": ok, "workflow": id, "problems": problems })
}

/// What the changed workflows may take once read, together: 500 of 20 steps.
const TOGETHER_MOST: usize = 48 * 1024 * 1024;

/// The problems of all of `files` together, each with what it would hold, or nothing when it goes:
/// one of them may call another that the app does not have yet. `queries` are the names of those
/// that changed with them.
pub(super) fn problems(
    mut state: StudioState,
    files: &[(String, Option<String>)],
    queries: &[String],
) -> Vec<Problem> {
    let Some(shelf) = state.shelf.clone() else {
        return Vec::new();
    };
    let texts = files.iter().filter_map(|(_, text)| text.as_deref());
    if texts.map(once_read).sum::<usize>() > TOGETHER_MOST {
        let hint = "Publish by pull request, where the repository's own tests check them.";
        let why = "The workflows that changed are too large to check together.";
        return vec![Problem::new("too-many-changes", hint, why.to_owned())];
    }
    let engine = match with_queries(&state, &saved_queries(&state)) {
        Ok(engine) => engine,
        Err(problems) => return problems,
    };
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
    changed.extend(who_runs(&workflows, |name| {
        queries.iter().any(|q| q == name)
    }));
    state.workflow_sources = Arc::new(sources);
    let edited = Edited {
        workflows,
        changed,
        taken: false,
    };
    found.extend(of_edited(
        &state,
        &engine,
        &drafts.iter().collect::<Vec<_>>(),
        &edited,
    ));
    found
}

/// The queries as they are where a save goes: the app that runs may not have them yet.
fn saved_queries(state: &StudioState) -> Queries {
    let saved = state.files.as_ref().map(|files| files.queries());
    // Where they cannot be read, neither can the draft, which says so.
    let saved = saved.and_then(Result::ok).flatten().unwrap_or_default();
    saved
        .into_iter()
        .map(|(name, one)| (name, one.text))
        .collect()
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

/// The workflows with a step that runs one of these queries.
fn who_runs(workflows: &[(String, Workflow)], these: impl Fn(&str) -> bool) -> Vec<String> {
    let runs = |workflow: &Workflow| {
        let mut found = false;
        each_step(&workflow.steps, "/steps", &mut |step, _| {
            let mut inputs = step.inputs.iter();
            found |=
                inputs.any(|(name, value)| name == "query" && value.as_str().is_some_and(&these));
        });
        found
    };
    let found = workflows.iter().filter(|(_, workflow)| runs(workflow));
    found.map(|(id, _)| id.clone()).collect()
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
    let slot = workflows.iter().position(|(id, _)| changed.contains(id));
    let id = draft.id.clone();
    changed.insert(id.clone());
    match slot {
        Some(slot) => workflows[slot] = (id, draft.workflow.clone()),
        None => workflows.push((id, draft.workflow.clone())),
    }
    // Whoever runs a query that changed is checked again too.
    changed.extend(who_runs(&workflows, |name| queries.contains_key(name)));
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
    of_edited(state, engine, &[draft], &edited(state, draft, queries))
}

/// The problems of `drafts`, which are in `edited`, and those they make in the ones that call them.
fn of_edited(
    state: &StudioState,
    engine: &Engine,
    drafts: &[&Draft],
    edited: &Edited,
) -> Vec<Problem> {
    let Edited {
        workflows,
        changed,
        taken,
    } = edited;
    let checked = engine.recheck(workflows, changed, &state.shapes);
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
