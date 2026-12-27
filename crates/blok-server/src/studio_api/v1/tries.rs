//! `POST /__blok/api/v1/try` (BLOK-444): runs a workflow while somebody still writes it, on the
//! nodes and the database of this `blokctl dev`. The request is written out, taken from a case of
//! its test file, or from a real run; a run also gives the outputs of the steps before one, so the
//! try starts there without calling them again. What it does otherwise than a run is the engine's
//! (`Engine::try_out`).

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use blok_domain::{AuthMode, BlokError, ErrorCategory, Principal, Workflow};
use blok_domain::{JsonSchema, coerce_text_fields, validate_and_apply_defaults};
use blok_engine::{Engine, RunPlan, RunSearch, TryAsk};
use blok_http::parse_cookie_header;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::check::{Queries, edited, known, of_draft, with_queries};
use super::files::{Headers, Refused, files, may_act};
use super::run::{history, plain, steps_on};
use super::steps::StepState;
use crate::studio_api::StudioState;

const NODE: &str = "studio.try";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Ask {
    /// The workflow's file, and what it would hold.
    file: String,
    text: String,
    /// Queries that are written with it and not saved yet: the text of each, by its name.
    #[serde(default)]
    queries: Queries,
    /// The request, written out: `{ body, query, params, headers }`.
    #[serde(default)]
    request: Option<Value>,
    /// Or the one of a case in the workflow's test file.
    #[serde(default)]
    case: Option<String>,
    /// Or the one of a run. Without any of the three: the run of `from`, else the last real one.
    #[serde(default)]
    run: Option<String>,
    /// Who calls; else who called that run or is signed in in that case.
    #[serde(default)]
    auth: Option<Principal>,
    /// Stop once this step ended.
    #[serde(default)]
    until: Option<String>,
    /// Start at a step, with what an earlier run returned before it.
    #[serde(default)]
    from: Option<Start>,
    /// Outputs that stand for steps, by path.
    #[serde(default)]
    pins: BTreeMap<String, Value>,
    /// The steps that may act outside the app, as `needs_confirmation` listed them.
    #[serde(default)]
    confirm: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    run: String,
    step: String,
}

/// What a try starts with.
pub(super) struct Call {
    pub(super) request: Value,
    pub(super) auth: Option<Principal>,
}

pub(super) async fn try_out(
    State(state): State<StudioState>,
    headers: Headers,
    Json(ask): Json<Ask>,
) -> Result<Response, Refused> {
    may_act(&state, &headers)?;
    if !files(&state)?.stays_here() {
        let why = "This app runs what was deployed. Try the draft with blokctl dev, or publish it for the tests of its repository.";
        return Err(refuse("read_only", ErrorCategory::Configuration, why).into());
    }
    if state.trace_store.is_none() {
        let why = "This app keeps no history of runs, where a try shows its steps.";
        return Err(refuse("no_history", ErrorCategory::Configuration, why).into());
    }
    let (id, engine) = match drafted(&state, &ask).await? {
        Ok(ready) => ready,
        Err(problems) => return Ok(problems),
    };
    let plan = engine.plan(&id).cloned();
    let plan = plan.ok_or_else(|| BlokError::unexpected("The draft made no plan.", NODE))?;
    let workflow = plan.definition(&id);
    let mut call = call(&state, &ask, &id, workflow).await?;
    if let Some(workflow) = workflow {
        accept(&mut call, workflow)?;
    }
    let earlier = match &ask.from {
        Some(start) => before(&state, start, &plan, &ask.pins).await?,
        None => BTreeMap::new(),
    };
    let how = TryAsk {
        until: ask.until,
        pins: ask.pins,
        earlier,
        confirmed: ask.confirm.into_iter().collect(),
        auth: call.auth,
    };
    let tried = engine.try_out(&id, call.request, how).await?;
    let (run, spans) = history(&state, &tried.run_id).await?;
    let run = run.ok_or_else(|| BlokError::unexpected("The try left no history.", NODE))?;
    let mut answer = plain(&state, &run, &spans, Some(&plan));
    answer["workflowFrom"] = json!("draft");
    answer["stopped"] = json!(tried.stopped);
    engine.redactor().redact(&mut answer);
    Ok(Json(answer).into_response())
}

fn refuse(code: &str, category: ErrorCategory, why: impl Into<String>) -> BlokError {
    BlokError::new(code, why.into(), NODE, category)
}

/// This app with the draft in it, or the answer that says what is wrong with the draft.
async fn drafted(
    state: &StudioState,
    ask: &Ask,
) -> Result<Result<(String, Engine), Response>, BlokError> {
    let (state, file, text) = (state.clone(), ask.file.clone(), ask.text.clone());
    let queries = ask.queries.clone();
    let work = move || {
        let shelf = state.shelf.as_ref().ok_or_else(|| {
            let why = "This app does not know its project's folder, so it cannot read a draft.";
            refuse("read_only", ErrorCategory::Configuration, why)
        })?;
        let draft = shelf.draft(&file, &text, &known(&state))?;
        let (app, problems) = match with_queries(&state, &queries) {
            Ok(app) => {
                let problems = of_draft(&state, &app, &draft, &queries);
                (Some(app), problems)
            }
            Err(problems) => (None, problems),
        };
        if problems.iter().any(blok_domain::Problem::is_error) {
            let message = "The workflow has problems to fix before it runs.";
            let body = json!({ "error": "draft_has_problems", "message": message,
                "workflow": draft.id, "problems": problems });
            return Ok(Err(
                (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response()
            ));
        }
        let edited = edited(&state, &draft, &queries);
        let app = app.as_deref().unwrap_or(&state.engine);
        let made = app.with_workflows(edited.workflows, &edited.changed, &state.shapes);
        let (engine, _) = made.map_err(|said| {
            let category = ErrorCategory::Configuration;
            refuse("draft_has_problems", category, said.join("\n"))
        })?;
        Ok(Ok((draft.id, engine)))
    };
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| BlokError::unexpected(e.to_string(), NODE))?
}

/// The request and the caller the ask names.
async fn call(
    state: &StudioState,
    ask: &Ask,
    id: &str,
    workflow: Option<&Workflow>,
) -> Result<Call, Refused> {
    let mut call = match (&ask.request, &ask.case, &ask.run) {
        (Some(request), None, None) => Call {
            request: request.clone(),
            auth: None,
        },
        (None, Some(name), None) => {
            let (files, file, name) = (files(state)?, ask.file.clone(), name.clone());
            let read = tokio::task::spawn_blocking(move || files.case(&file, &name)).await;
            let read = read.map_err(|e| BlokError::unexpected(e.to_string(), NODE))?;
            of_case(&read?, workflow)?
        }
        (None, None, Some(run)) => of_run(state, run).await?,
        (None, None, None) => {
            let run = match &ask.from {
                Some(start) => start.run.clone(),
                None => last_run(state, id).await?.ok_or_else(no_request)?,
            };
            of_run(state, &run).await?
        }
        _ => return Err(one_of_three().into()),
    };
    if let Some(auth) = &ask.auth {
        call.auth = Some(auth.clone());
    }
    Ok(call)
}

pub(super) fn one_of_three() -> BlokError {
    let why = "Give one of \"request\", \"case\" and \"run\".";
    refuse("invalid_request", ErrorCategory::Validation, why)
}

pub(super) fn no_request() -> BlokError {
    let why = "This workflow has not run yet, so there is no request to use. Write one, or name a case of its tests.";
    refuse("no_request", ErrorCategory::NotFound, why)
}

/// The last run of a workflow that was no try.
pub(super) async fn last_run(state: &StudioState, id: &str) -> Result<Option<String>, BlokError> {
    let Some(store) = &state.trace_store else {
        return Ok(None);
    };
    let search = RunSearch {
        workflow_id: Some(id.to_owned()),
        limit: 1,
        now_ms: state.clock.now_ms(),
        ..RunSearch::default()
    };
    let found = store.search_runs(&search).await?;
    Ok(found.runs.into_iter().next().map(|run| run.id))
}

/// The request of a run, as far as it was kept.
pub(super) async fn of_run(state: &StudioState, id: &str) -> Result<Call, BlokError> {
    if let Some(journal) = &state.journal
        && let Some(run) = journal.get_run(id).await?
    {
        return Ok(Call {
            request: run.input,
            auth: run.auth,
        });
    }
    let (run, spans) = history(state, id).await?;
    if run.is_none() {
        let why = format!("No run \"{id}\" is kept.");
        return Err(refuse("run_not_found", ErrorCategory::NotFound, why));
    }
    let own = spans.iter().find(|span| span.span.path.is_none());
    let input = own.and_then(|span| span.values.as_ref()?.input.clone());
    let request = input.ok_or_else(|| {
        let why = format!("The request of run \"{id}\" was not kept. Write one.");
        refuse("request_not_kept", ErrorCategory::Conflict, why)
    })?;
    Ok(Call {
        request,
        auth: None,
    })
}

/// The request a test case sends, as the app's router would hand it to the workflow.
pub(super) fn of_case(case: &Value, workflow: Option<&Workflow>) -> Result<Call, BlokError> {
    let http = workflow.and_then(|w| w.trigger.as_ref()?.http.as_ref());
    if case.get("body").is_none()
        && ["lines", "frames", "rawBase64"]
            .iter()
            .any(|k| case.get(k).is_some())
    {
        let why = "This case sends its body in pieces or as bytes, which a try cannot. Run it with blokctl test.";
        return Err(refuse("case_not_supported", ErrorCategory::Validation, why));
    }
    let route = http.map_or("/", |http| http.path.as_str());
    let path = case.get("path").and_then(Value::as_str).unwrap_or(route);
    let (path, asked) = path.split_once('?').unwrap_or((path, ""));
    let params = http.and_then(|http| {
        let aliases = http
            .aliases
            .iter()
            .filter_map(|alias| alias.path.as_deref());
        let mut routes = std::iter::once(route).chain(aliases);
        routes.find_map(|route| params_of(route, path))
    });
    let mut query = query_of(asked);
    if let Some(Value::Object(more)) = case.get("query") {
        query.extend(more.clone());
    }
    let subject = case.get("auth").and_then(Value::as_str);
    Ok(Call {
        request: json!({
            "body": case.get("body").cloned().unwrap_or(Value::Null),
            "query": query,
            "params": params.unwrap_or_default(),
            "headers": case.get("headers").cloned().unwrap_or_else(|| json!({})),
            "path": path,
        }),
        auth: subject.map(|subject| Principal {
            subject: subject.to_owned(),
            tenant_id: None,
            roles: Vec::new(),
            scopes: Vec::new(),
            claims: BTreeMap::new(),
        }),
    })
}

fn query_of(text: &str) -> Map<String, Value> {
    let uri = format!("/?{text}").parse::<Uri>().ok();
    let read = uri.and_then(|uri| Query::<Map<String, Value>>::try_from_uri(&uri).ok());
    read.map(|Query(query)| query).unwrap_or_default()
}

/// The values of a route's `:params` in `path`, if it is one of its addresses.
fn params_of(route: &str, path: &str) -> Option<Map<String, Value>> {
    let mut params = Map::new();
    let mut parts = path.trim_matches('/').split('/');
    let decoded = |text: &str| {
        let query = query_of(&format!("v={}", text.replace('+', "%2B")));
        query.get("v").cloned().unwrap_or_else(|| json!(text))
    };
    for own in route.trim_matches('/').split('/') {
        if let Some(name) = own.strip_prefix('*') {
            let rest: Vec<&str> = parts.collect();
            params.insert(name.to_owned(), decoded(&rest.join("/")));
            return Some(params);
        }
        let part = parts.next()?;
        match own.strip_prefix(':') {
            Some(name) => {
                params.insert(name.to_owned(), decoded(part));
            }
            None if own == part => {}
            None => return None,
        }
    }
    parts.next().is_none().then_some(params)
}

/// Holds the request to what the route takes, as its router does: the caller, the headers' names,
/// the cookies among them, and the body's schema.
fn accept(call: &mut Call, workflow: &Workflow) -> Result<(), BlokError> {
    let http = workflow.trigger.as_ref().and_then(|t| t.http.as_ref());
    let Some(http) = http else {
        return Ok(());
    };
    let signed_in = http
        .auth
        .as_ref()
        .is_some_and(|a| a.mode == AuthMode::Required);
    if signed_in && call.auth.is_none() {
        let why =
            "This workflow needs somebody signed in. Say who in \"auth\": { \"subject\": \"..\" }.";
        return Err(refuse("needs_auth", ErrorCategory::Validation, why));
    }
    let Value::Object(request) = &mut call.request else {
        let why = "\"request\" is an object: { \"body\", \"query\", \"params\", \"headers\" }.";
        return Err(refuse("invalid_request", ErrorCategory::Validation, why));
    };
    for part in ["query", "params", "headers", "cookies"] {
        let slot = request.entry(part).or_insert(Value::Null);
        if slot.is_null() {
            *slot = json!({});
        }
    }
    if let Some(Value::Object(headers)) = request.get_mut("headers") {
        let named = std::mem::take(headers).into_iter();
        headers.extend(named.map(|(name, value)| (name.to_ascii_lowercase(), value)));
        let sent = headers.get("cookie").and_then(Value::as_str);
        let sent = sent.map(parse_cookie_header).unwrap_or_default();
        if let Some(Value::Object(cookies)) = request.get_mut("cookies") {
            for (name, value) in sent {
                cookies.entry(name).or_insert(Value::String(value));
            }
        }
    }
    let method = http.method.as_str();
    request.entry("method").or_insert_with(|| json!(method));
    for (part, schema) in [("query", &http.query), ("body", &http.body)] {
        let Some(schema) = schema else { continue };
        let given = request.remove(part).unwrap_or(Value::Null);
        request.insert(part.to_owned(), held_to(schema, part, given)?);
    }
    Ok(())
}

fn held_to(schema: &JsonSchema, part: &str, given: Value) -> Result<Value, BlokError> {
    let mut given = match given {
        Value::Null => json!({}),
        given => given,
    };
    if part == "query" {
        coerce_text_fields(&mut given, schema);
    }
    validate_and_apply_defaults(schema, given).map_err(|why| {
        let why = format!("The request's {part}: {why}");
        refuse("invalid_request", ErrorCategory::Validation, why)
    })
}

/// What the run returned at every step before the one to start at. A step that ran and whose
/// output is gone stops the try before it starts: calling it again is what nobody asked for.
async fn before(
    state: &StudioState,
    start: &Start,
    plan: &RunPlan,
    pins: &BTreeMap<String, Value>,
) -> Result<BTreeMap<String, Value>, BlokError> {
    let steps = steps_on(state, &start.run, plan).await?.ok_or_else(|| {
        let why = format!("No run \"{}\" is kept.", start.run);
        refuse("run_not_found", ErrorCategory::NotFound, why)
    })?;
    let item = format!("{}[", start.step);
    let at = steps
        .iter()
        .position(|step| step.path == start.step || step.path.starts_with(&item));
    let at = at.ok_or_else(|| {
        let why = format!("The workflow has no step \"{}\".", start.step);
        refuse("unknown_step", ErrorCategory::Validation, why)
    })?;
    let inside = |path: &str, of: &str| path.strip_prefix(of).is_some_and(|r| r.starts_with(':'));
    let (mut earlier, mut lost) = (BTreeMap::new(), Vec::new());
    for step in &steps[..at] {
        let path = step.path.as_str();
        let covered = |known: &String| known == path || inside(path, known);
        let known = pins.keys().chain(earlier.keys()).any(covered);
        if step.state == StepState::NotRun || known || inside(&start.step, path) {
            continue;
        }
        let output = step.output.get("value").cloned();
        match output {
            Some(output) if step.kind == "wait" => {
                let payload = output.get("payload").cloned();
                earlier.insert(path.to_owned(), payload.unwrap_or_default());
            }
            Some(output) => {
                earlier.insert(path.to_owned(), output);
            }
            // A wait for a time gives nothing, and a workflow's own steps make its answer again.
            None if step.kind == "wait" => {}
            None if step
                .node
                .as_deref()
                .is_some_and(|n| plan.definition(n).is_some()) => {}
            None => lost.push(path.to_owned()),
        }
    }
    if lost.is_empty() {
        return Ok(earlier);
    }
    let why = format!(
        "Run \"{}\" does not have what these steps returned: {}. Fix their outputs in \"pins\", or start earlier.",
        start.run,
        lost.join(", ")
    );
    let err = refuse("output_not_kept", ErrorCategory::Conflict, why);
    Err(err.with_details(json!({ "steps": lost })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_gives_the_routes_params() {
        let params = params_of("/orders/:id/files/*name", "/orders/7/files/a%20b/c.txt");
        assert_eq!(
            params,
            json!({ "id": "7", "name": "a b/c.txt" })
                .as_object()
                .cloned()
        );
        assert_eq!(params_of("/orders/:id", "/orders/7/items"), None);
        assert_eq!(params_of("/orders", "/orders"), Some(Map::new()));
    }
}
