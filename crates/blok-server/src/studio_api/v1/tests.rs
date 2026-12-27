//! `/__blok/api/v1/tests` (BLOK-445): the project's tests, run, followed and stopped, and a case
//! made of a request the app had. The tests are the terminal's (`blokctl test`, `prove`).

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use blok_domain::{BlokError, ErrorCategory};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use super::files::{Headers, Refused, Reply, files, may_act};
use super::{test_case, tries};
use crate::realtime::live::closed;
use crate::studio_api::StudioState;
use crate::studio_api::tests::{ProjectTests, TestJob, What};

const NODE: &str = "studio.tests";

pub fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok/api/v1/tests", get(list).post(start))
        .route("/__blok/api/v1/tests/cases", post(test_case::add))
        .route("/__blok/api/v1/tests/runs/:id", get(one).delete(cancel))
        .route("/__blok/api/v1/tests/runs/:id/live", get(follow))
}

fn tests(state: &StudioState) -> Result<Arc<dyn ProjectTests>, Refused> {
    state.tests.clone().ok_or_else(|| {
        let why = "Tests run where the project is, with blokctl dev or blokctl test, not in the published app.";
        Refused(BlokError::new("read_only", why, NODE, ErrorCategory::Configuration))
    })
}

fn job(state: &StudioState, id: &str) -> Result<Arc<TestJob>, Refused> {
    let found = tests(state)?.jobs().into_iter().find(|job| job.id == id);
    found.ok_or_else(|| {
        let why = format!(
            "There is no run of tests \"{id}\": blokctl dev keeps the last ones until it stops."
        );
        Refused(BlokError::new(
            "tests_not_found",
            why,
            NODE,
            ErrorCategory::NotFound,
        ))
    })
}

async fn list(State(state): State<StudioState>) -> Reply {
    let tests = tests(&state)?;
    let jobs: Vec<Value> = tests.jobs().iter().map(|job| job.summary()).collect();
    let known = tokio::task::spawn_blocking(move || tests.known()).await;
    let mut known = known.map_err(|e| BlokError::unexpected(e.to_string(), NODE))??;
    known["runs"] = json!(jobs);
    Ok(Json(known))
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Kind {
    Cases,
    Properties,
    Faults,
    Proofs,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ask {
    kind: Kind,
    /// Words of ids or files, as the terminal takes them; all when there is none.
    #[serde(default)]
    only: Vec<String>,
    seed: Option<u64>,
    cases: Option<u32>,
    /// What `faults` runs, and the request it gives it: written out, of a case, or of a run.
    /// Without any, the last real run's, else an empty one.
    workflow: Option<String>,
    request: Option<Value>,
    case: Option<String>,
    run: Option<String>,
    auth: Option<String>,
}

async fn start(
    State(state): State<StudioState>,
    headers: Headers,
    Json(ask): Json<Ask>,
) -> Result<Response, Refused> {
    let tests = tests(&state)?;
    may_act(&state, &headers)?;
    let what = match ask.kind {
        Kind::Cases => What::Cases { only: ask.only },
        Kind::Proofs => What::Proofs { only: ask.only },
        Kind::Properties => What::Properties {
            only: ask.only,
            seed: ask.seed,
            cases: ask.cases,
        },
        Kind::Faults => faults(&state, ask).await?,
    };
    let job = tests.start(what)?;
    Ok((StatusCode::ACCEPTED, Json(job.summary())).into_response())
}

async fn faults(state: &StudioState, ask: Ask) -> Result<What, Refused> {
    let id = ask.workflow.unwrap_or_default();
    let workflow = workflow(state, &id)?;
    let (call, from) = match (ask.request, ask.case, ask.run) {
        (Some(request), None, None) => (
            tries::Call {
                request,
                auth: None,
            },
            json!("request"),
        ),
        (None, Some(name), None) => {
            let (files, file) = (files(state)?, file_of(state, &id)?);
            let wanted = name.clone();
            let read = tokio::task::spawn_blocking(move || files.case(&file, &wanted)).await;
            let read = read.map_err(|e| BlokError::unexpected(e.to_string(), NODE))??;
            let call = tries::of_case(&read, Some(workflow))?;
            (call, json!({ "case": name }))
        }
        (None, None, run) => {
            let run = match run {
                Some(run) => Some(run),
                None => tries::last_run(state, &id).await?,
            };
            match run {
                Some(run) => (tries::of_run(state, &run).await?, json!({ "run": run })),
                None => (
                    tries::Call {
                        request: json!({}),
                        auth: None,
                    },
                    json!("empty"),
                ),
            }
        }
        _ => return Err(tries::one_of_three().into()),
    };
    Ok(What::Faults {
        workflow: id,
        auth: ask.auth.or(call.auth.map(|auth| auth.subject)),
        from,
        input: call.request,
    })
}

pub(super) fn workflow<'s>(
    state: &'s StudioState,
    id: &str,
) -> Result<&'s blok_domain::Workflow, Refused> {
    let mut known = state.workflows.iter();
    let found = known.find_map(|(known, workflow)| (known == id).then_some(workflow));
    found.ok_or_else(|| {
        let why = format!("No workflow \"{id}\" is loaded.");
        Refused(BlokError::new(
            "workflow_not_found",
            why,
            NODE,
            ErrorCategory::NotFound,
        ))
    })
}

/// The file a workflow is written in.
pub(super) fn file_of(state: &StudioState, id: &str) -> Result<String, BlokError> {
    let source = state.workflow_sources.get(id);
    source.map(|source| source.file.clone()).ok_or_else(|| {
        let why = format!("The file of \"{id}\" is not known.");
        BlokError::new("file_not_found", why, NODE, ErrorCategory::NotFound)
    })
}

#[derive(Debug, Deserialize)]
struct Seen {
    /// How many lines the caller has.
    #[serde(default)]
    after: usize,
}

async fn one(
    State(state): State<StudioState>,
    Path(id): Path<String>,
    Query(seen): Query<Seen>,
) -> Reply {
    let job = job(&state, &id)?;
    // The lines last, so `state` never says it ended while its end is missing from them.
    let mut answer = job.summary();
    answer["events"] = json!(job.after(seen.after));
    Ok(Json(answer))
}

async fn cancel(
    State(state): State<StudioState>,
    Path(id): Path<String>,
    headers: Headers,
) -> Result<Response, Refused> {
    let job = job(&state, &id)?;
    may_act(&state, &headers)?;
    let ended = job.has_ended();
    if !ended {
        job.cancel();
    }
    let status = if ended {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    };
    Ok((status, Json(job.summary())).into_response())
}

/// Each line as an event of its name, from the first the caller does not have.
async fn follow(
    State(state): State<StudioState>,
    Path(id): Path<String>,
    Query(seen): Query<Seen>,
    headers: HeaderMap,
) -> Result<Response, Refused> {
    let job = job(&state, &id)?;
    let last = headers.get("last-event-id").and_then(|v| v.to_str().ok());
    let mut seen = last.and_then(|id| id.parse().ok()).unwrap_or(seen.after);
    let (out, events) = mpsc::channel::<Result<Event, Infallible>>(64);
    let mut closing = state.realtime_hub.closing();
    tokio::spawn(async move {
        let mut news = job.news();
        loop {
            news.mark_unchanged();
            for line in job.after(seen) {
                seen += 1;
                let name = line["event"].as_str().unwrap_or("line");
                let event = Event::default().event(name).id(seen.to_string());
                let sent = out.send(Ok(event.data(line.to_string()))).await;
                if sent.is_err() || line["event"] == "end" {
                    return;
                }
            }
            if job.has_ended() && job.after(seen).is_empty() {
                return;
            }
            tokio::select! {
                () = closed(&mut closing) => return,
                () = out.closed() => return,
                changed = news.changed() => if changed.is_err() { return },
            }
        }
    });
    let ping = KeepAlive::new()
        .interval(Duration::from_secs(15))
        .text("ping");
    Ok(Sse::new(ReceiverStream::new(events))
        .keep_alive(ping)
        .into_response())
}
