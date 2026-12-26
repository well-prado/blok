//! Studio Runs, Metrics & Durable Replay API (`/__blok/runs*`, `/__blok/metrics`, `/__blok/api/runs*`).

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use blok_domain::{BlokError, Principal};
use blok_engine::{
    CODE_RUN_NOT_FOUND, Rerun, RerunAsk, RunRow, RunSearch, RunState, RunStatus, SignalTarget,
    TraceQuery,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::studio_api::StudioState;
use crate::studio_api::run_filter::{Listed, invalid, no_history, server_error, shown};
use crate::studio_api::trace_view::trace_view;

pub fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok/runs", get(list_runs_loosely))
        .route("/__blok/runs/:id", get(get_run))
        .route("/__blok/runs/:id/spans", get(get_spans))
        .route("/__blok/runs/:id/replay", post(resume_run))
        .route("/__blok/metrics", get(get_metrics))
        .route("/__blok/api/runs", get(list_runs))
        .route("/__blok/api/runs/:id", get(get_run))
        .route("/__blok/api/runs/:id/spans", get(get_spans))
        .route("/__blok/api/runs/:id/resume", post(resume_run))
        .route("/__blok/api/runs/:id/signals/:name", post(signal_run))
        .route("/__blok/api/runs/:id/abandon", post(abandon_run))
        .route("/__blok/api/runs/:id/cancel", post(cancel_run))
        .route("/__blok/api/runs/:id/rerun", post(rerun))
        .route("/__blok/api/runs/rerun", post(rerun_failed))
        .route("/__blok/api/keys/:key/signals/:name", post(signal_key))
        .route("/__blok/api/keys/:key/cancel", post(cancel_key))
}

#[derive(Debug, Deserialize)]
struct AbandonBody {
    reason: String,
}

/// Gives up on a `stuck` or `failed` run (CLOUD-35): `{reason}`; the signed-in principal, when
/// Studio requires one, is recorded as who did it.
async fn abandon_run(
    State(state): State<StudioState>,
    Path(run_id): Path<String>,
    principal: Option<Extension<Principal>>,
    body: Bytes,
) -> (StatusCode, Json<Value>) {
    let reason = match serde_json::from_slice::<AbandonBody>(&body) {
        Ok(body) if !body.reason.trim().is_empty() => body.reason,
        _ => {
            let message = "Send {\"reason\": \"...\"}: why the run is given up.";
            let reply = json!({ "error": "invalid_request", "message": message });
            return (StatusCode::BAD_REQUEST, Json(reply));
        }
    };
    let by = principal.map(|Extension(p)| p.subject);
    match state.engine.abandon_run(&run_id, &reason, by).await {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({ "run": run_id, "status": "abandoned" })),
        ),
        Err(err) => refused(&err),
    }
}

/// Unknown fields are refused: a misspelled `undo` would undo what the caller meant to keep.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelBody {
    reason: String,
    #[serde(default = "yes")]
    undo: bool,
}

const fn yes() -> bool {
    true
}

/// Stops a run and the runs it started (BLOK-416): `{reason, undo?}`; 200 once it is `cancelled`,
/// 202 while whoever holds it still stops it or a worker undoes its steps.
async fn cancel_run(
    State(state): State<StudioState>,
    Path(run_id): Path<String>,
    principal: Option<Extension<Principal>>,
    body: Bytes,
) -> (StatusCode, Json<Value>) {
    cancel(&state, SignalTarget::Run(run_id), principal, &body).await
}

/// Stops the unfinished run that holds a key.
async fn cancel_key(
    State(state): State<StudioState>,
    Path(key): Path<String>,
    principal: Option<Extension<Principal>>,
    body: Bytes,
) -> (StatusCode, Json<Value>) {
    cancel(&state, SignalTarget::Key(key), principal, &body).await
}

async fn cancel(
    state: &StudioState,
    target: SignalTarget,
    principal: Option<Extension<Principal>>,
    body: &[u8],
) -> (StatusCode, Json<Value>) {
    let asked = match serde_json::from_slice::<CancelBody>(body) {
        Ok(asked) if !asked.reason.trim().is_empty() => asked,
        _ => {
            let message = "Send {\"reason\": \"...\"}, why the run stops, and \"undo\": false to keep what its steps did.";
            let reply = json!({ "error": "invalid_request", "message": message });
            return (StatusCode::BAD_REQUEST, Json(reply));
        }
    };
    let by = principal.map(|Extension(p)| p.subject);
    let ended = state
        .engine
        .cancel_run(&target, &asked.reason, by, asked.undo);
    match ended.await {
        Ok((run, RunStatus::Cancelled)) => (
            StatusCode::OK,
            Json(json!({ "run": run, "status": "cancelled" })),
        ),
        Ok((run, _)) => (
            StatusCode::ACCEPTED,
            Json(json!({ "run": run, "status": "cancelling" })),
        ),
        Err(err) => refused(&err),
    }
}

/// `version`: the workflow loaded now, or the one the first run had. `fill` gives the values an
/// ended run no longer keeps, by JSON pointer. Unknown fields are refused.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct RerunBody {
    version: Version,
    fill: Map<String, Value>,
    dry_run: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Version {
    #[default]
    Current,
    Original,
}

/// Which failed runs run again: those of a workflow, of an error, or both.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RerunFailedBody {
    workflow: Option<String>,
    code: Option<String>,
    since_ms: Option<u64>,
    #[serde(default = "a_few")]
    limit: usize,
}

const fn a_few() -> usize {
    20
}

/// How many runs one request may start, and how many failed ones it looks at to find them.
const RERUN_MAX: usize = 100;
const RERUN_LOOKS_AT: u32 = 500;

pub(super) fn idempotency_key(headers: &HeaderMap) -> Option<String> {
    let key = headers.get("idempotency-key")?.to_str().ok()?;
    Some(key.to_owned())
}

/// Runs a run again with its input (BLOK-417), as a new run this process starts at once: 201, or
/// 200 when the same `Idempotency-Key` already made it. `dryRun` only says what it would repeat.
async fn rerun(
    State(state): State<StudioState>,
    Path(run_id): Path<String>,
    principal: Option<Extension<Principal>>,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, Json<Value>) {
    let text: &[u8] = if body.is_empty() { b"{}" } else { &body };
    let asked = match serde_json::from_slice::<RerunBody>(text) {
        Ok(asked) => asked,
        Err(err) => return invalid(&err.to_string()),
    };
    let ask = RerunAsk {
        key: idempotency_key(&headers),
        by: principal.map(|Extension(p)| p.subject),
        original_version: asked.version == Version::Original,
        fill: asked.fill,
        batch: None,
    };
    if asked.dry_run {
        return match state.engine.plan_rerun(&run_id, &ask).await {
            Ok(plan) => (
                StatusCode::OK,
                Json(
                    json!({ "retryOf": run_id, "missing": plan.missing, "repeats": plan.repeats }),
                ),
            ),
            Err(err) => refused(&err),
        };
    }
    match start_again(&state, &run_id, &ask).await {
        Ok(new) => {
            let status = if new.created {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            let answer = json!({ "runId": new.record.run_id, "retryOf": run_id,
                "repeats": new.repeats });
            (status, Json(answer))
        }
        Err(err) => refused(&err),
    }
}

/// Creates the new run held by this process and runs it in the background; if the process dies, a
/// worker takes it once its lease runs out.
pub(super) async fn start_again(
    state: &StudioState,
    run_id: &str,
    ask: &RerunAsk,
) -> Result<Rerun, BlokError> {
    let new = state.engine.rerun(run_id, ask, true).await?;
    if new.created {
        let (engine, run) = (Arc::clone(&state.engine), new.record.clone());
        tokio::spawn(async move {
            // How it ends is on the run.
            let _ = engine.run_claimed(run).await;
        });
    }
    Ok(new)
}

/// Runs the failed runs of a workflow or an error again, each once: asking twice, or again later,
/// starts none a second time unless another `Idempotency-Key` says so. The ones that cannot run
/// again are listed with why.
async fn rerun_failed(
    State(state): State<StudioState>,
    principal: Option<Extension<Principal>>,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, Json<Value>) {
    let asked = match serde_json::from_slice::<RerunFailedBody>(&body) {
        Ok(asked) if asked.workflow.is_some() || asked.code.is_some() => asked,
        Ok(_) => return invalid("Name the \"workflow\", the error \"code\", or both."),
        Err(err) => return invalid(&err.to_string()),
    };
    let Some(store) = &state.trace_store else {
        return no_history();
    };
    let search = RunSearch {
        workflow_id: asked.workflow.clone(),
        error_code: asked.code.clone(),
        since_ms: asked.since_ms,
        states: vec![RunState::Failed, RunState::Compensated, RunState::Abandoned],
        limit: RERUN_LOOKS_AT,
        now_ms: state.clock.now_ms(),
        ..RunSearch::default()
    };
    let failed = match store.search_runs(&search).await {
        Ok(page) => page.runs,
        Err(err) => return server_error(&err),
    };
    let ask = RerunAsk {
        key: idempotency_key(&headers).or_else(|| Some("all failed".to_owned())),
        by: principal.map(|Extension(p)| p.subject),
        ..RerunAsk::default()
    };
    let (mut reruns, mut skipped) = (Vec::new(), Vec::new());
    for run in &failed {
        if reruns.len() >= asked.limit.clamp(1, RERUN_MAX) {
            break;
        }
        match start_again(&state, &run.id, &ask).await {
            // One an earlier request already ran again.
            Ok(new) if !new.created => {}
            Ok(new) => {
                reruns.push(json!({ "runId": new.record.run_id, "retryOf": run.id }));
            }
            Err(err) => skipped.push(json!({ "runId": run.id, "error": err.code,
                "message": err.message })),
        }
    }
    (
        StatusCode::OK,
        Json(json!({ "reruns": reruns, "skipped": skipped })),
    )
}

/// The answer to a request the run's state does not allow.
fn refused(err: &blok_domain::BlokError) -> (StatusCode, Json<Value>) {
    let status = err
        .http_status
        .and_then(|s| StatusCode::from_u16(s).ok())
        .unwrap_or(StatusCode::CONFLICT);
    let mut answer = json!({ "error": err.code, "message": err.message });
    let details = err.extra.as_ref().and_then(|extra| extra.details.as_ref());
    if let Some(missing) = details.and_then(|details| details.get("missing")) {
        answer["missing"] = missing.clone();
    }
    (status, Json(answer))
}

/// Signals a run by id; the body is the payload, `Idempotency-Key` its dedupe key (ADR 0022).
async fn signal_run(
    State(state): State<StudioState>,
    Path((run_id, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, Json<Value>) {
    send_signal(&state, SignalTarget::Run(run_id), &name, &headers, &body).await
}

/// Signals the unfinished run that holds a key.
async fn signal_key(
    State(state): State<StudioState>,
    Path((key, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, Json<Value>) {
    send_signal(&state, SignalTarget::Key(key), &name, &headers, &body).await
}

async fn send_signal(
    state: &StudioState,
    target: SignalTarget,
    name: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> (StatusCode, Json<Value>) {
    let payload = if body.is_empty() {
        Value::Null
    } else {
        match serde_json::from_slice(body) {
            Ok(payload) => payload,
            Err(err) => {
                let reply = json!({ "error": "invalid_json", "message": err.to_string() });
                return (StatusCode::BAD_REQUEST, Json(reply));
            }
        }
    };
    let dedupe = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok());
    match state.engine.signal(&target, name, &payload, dedupe).await {
        Ok(run) => (StatusCode::ACCEPTED, Json(json!({ "run": run }))),
        Err(err) => {
            let status = if err.code == CODE_RUN_NOT_FOUND {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            (
                status,
                Json(json!({ "error": err.code, "message": err.message })),
            )
        }
    }
}

/// Most runs of one answer.
const LIST_MAX: u32 = 500;

/// `GET /__blok/api/runs`: the filters of v1 and `ok`; one BLOK does not know is refused.
async fn list_runs(
    State(state): State<StudioState>,
    Query(pairs): Query<Vec<(String, String)>>,
) -> (StatusCode, Json<Value>) {
    let strict = |listed: Listed| listed.strict(&["ok"]);
    match Listed::read(pairs, LIST_MAX).and_then(strict) {
        Ok(listed) => listed_runs(&state, listed).await,
        Err(why) => invalid(&why),
    }
}

/// `GET /__blok/runs`, what the Studio of today reads: it sends filters of its own (`env`,
/// `offset`), which are left out as before.
async fn list_runs_loosely(
    State(state): State<StudioState>,
    Query(pairs): Query<Vec<(String, String)>>,
) -> (StatusCode, Json<Value>) {
    let known = |(name, value): &(String, String)| match name.as_str() {
        "status" => RunState::parse(value).is_some(),
        "ok" | "limit" | "after" | "tag" => true,
        "workflow" | "q" => !value.is_empty(),
        _ => false,
    };
    let pairs = pairs.into_iter().filter(known).collect();
    match Listed::read(pairs, LIST_MAX) {
        Ok(listed) => listed_runs(&state, listed).await,
        Err(why) => invalid(&why),
    }
}

async fn listed_runs(state: &StudioState, mut listed: Listed) -> (StatusCode, Json<Value>) {
    let Some(store) = &state.trace_store else {
        return no_history();
    };
    let ok = std::mem::take(&mut listed.others);
    let ok = match ok.last().map(|(_, value)| value.as_str()) {
        None => None,
        Some("true") => Some(true),
        Some("false") => Some(false),
        Some(_) => return invalid("\"ok\" is true or false."),
    };
    let mut search = match listed.search(state.clock.now_ms()) {
        Ok(search) => search,
        Err(why) => return invalid(&why),
    };
    if let Some(ok) = ok {
        let all = RunState::ALL.into_iter();
        let all = all.filter(|state| search.takes(*state) && went(*state) == Some(ok));
        search.states = all.collect();
        if search.states.is_empty() {
            return shown(state, json!({ "runs": [], "next": null }));
        }
    }
    match store.search_runs(&search).await {
        Ok(page) => {
            let runs: Vec<Value> = page.runs.iter().map(run_row).collect();
            let next = page.next.map(|next| next.to_string());
            shown(state, json!({ "runs": runs, "next": next }))
        }
        Err(err) => server_error(&err),
    }
}

/// Whether a run went well; none while it still may.
const fn went(state: RunState) -> Option<bool> {
    match state {
        RunState::Completed => Some(true),
        RunState::Failed
        | RunState::Compensated
        | RunState::Cancelled
        | RunState::Abandoned
        | RunState::Stuck => Some(false),
        _ => None,
    }
}

/// A run as this list has answered it since before v1. `ok` is null while the run is open: one
/// that waits did not fail (BLOK-422).
fn run_row(run: &RunRow) -> Value {
    let ok = went(run.status);
    json!({
        "runId": run.id,
        "workflowId": run.workflow,
        "status": run.status,
        "ok": ok,
        "errorCode": run.error_code.as_ref().filter(|_| ok == Some(false)),
        "durationMs": run.worked_ms,
        "startedAtMs": run.started_at_ms,
        "traceId": run.trace_id,
        "number": run.number,
        "startedBy": run.facts.started_by,
        "subject": run.facts.subject,
        "tags": run.facts.tags,
    })
}

/// The latest 1,000 runs in numbers. One that waits, is queued or tries again is `open`, never
/// `failed`, and the average is of the time runs worked, not of what they waited.
async fn get_metrics(State(state): State<StudioState>) -> (StatusCode, Json<Value>) {
    let mut runs = Vec::new();
    if let Some(store) = &state.trace_store {
        let latest = RunSearch {
            limit: 1_000,
            now_ms: state.clock.now_ms(),
            ..RunSearch::default()
        };
        match store.search_runs(&latest).await {
            Ok(page) => runs = page.runs,
            Err(err) => return server_error(&err),
        }
    }
    let many = |is: fn(RunState) -> bool| runs.iter().filter(|run| is(run.status)).count();
    let worked: Vec<f64> = runs.iter().filter_map(|run| run.worked_ms).collect();
    #[allow(clippy::cast_precision_loss)]
    let average = worked.iter().sum::<f64>() / worked.len().max(1) as f64;
    (
        StatusCode::OK,
        Json(json!({
            "totalRuns": runs.len(),
            "succeeded": many(|state| state == RunState::Completed),
            "failed": many(RunState::is_failure),
            "cancelled": many(|state| state == RunState::Cancelled),
            "waiting": many(|state| state == RunState::Waiting),
            "open": many(|state| went(state).is_none()),
            "avgDurationMs": average,
        })),
    )
}

async fn get_run(
    State(state): State<StudioState>,
    Path(run_id): Path<String>,
) -> (StatusCode, Json<Value>) {
    if let Some(journal) = &state.journal {
        let found = match journal.get_run(&run_id).await {
            Ok(Some(run)) => journal
                .list_events(&run_id)
                .await
                .map(|events| Some((run, events))),
            Ok(None) => Ok(None),
            Err(err) => Err(err),
        };
        match found {
            Ok(Some((mut run, events))) => {
                // An open run keeps the cookies and credential headers its workflow reads.
                run.input = blok_engine::redact_run_input(&run.input);
                return shown(&state, json!({ "run": run, "events": events }));
            }
            Ok(None) => {}
            Err(err) => return server_error(&err),
        }
    }
    trace_run(&state, &run_id).await
}

/// A run that needed no journal (no effects, waits or undo) is only in the trace.
async fn trace_run(state: &StudioState, run_id: &str) -> (StatusCode, Json<Value>) {
    let Some(store) = &state.trace_store else {
        return if state.journal.is_some() {
            not_found()
        } else {
            (
                StatusCode::NOT_IMPLEMENTED,
                Json(json!({ "error": "journal_not_configured" })),
            )
        };
    };
    let query = TraceQuery {
        run_id: Some(run_id.to_owned()),
        limit: 1,
        ..TraceQuery::default()
    };
    match store.query_runs(&query).await {
        Ok(runs) => match runs.into_iter().next() {
            Some(run) => shown(state, json!({ "run": run, "events": [], "durable": false })),
            None => not_found(),
        },
        Err(err) => server_error(&err),
    }
}

fn not_found() -> (StatusCode, Json<Value>) {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": "run_not_found" })),
    )
}

/// A run's spans, and (CLOUD-15) the whole trace it belongs to: the other BLOK runs of it and the
/// spans outside services sent, under `trace` (`null` when the run is not in the history).
async fn get_spans(
    State(state): State<StudioState>,
    Path(run_id): Path<String>,
) -> (StatusCode, Json<Value>) {
    let Some(store) = &state.trace_store else {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({ "error": "trace_store_not_configured" })),
        );
    };
    let spans = match store.get_spans(&run_id).await {
        Ok(spans) => spans,
        Err(err) => return server_error(&err),
    };
    let query = TraceQuery {
        run_id: Some(run_id),
        limit: 1,
        ..TraceQuery::default()
    };
    let trace = match store.query_runs(&query).await {
        Ok(runs) => match runs.first() {
            Some(run) => match trace_view(store.as_ref(), run).await {
                Ok(view) => Some(view),
                Err(err) => return server_error(&err),
            },
            None => None,
        },
        Err(err) => return server_error(&err),
    };
    shown(&state, json!({ "spans": spans, "trace": trace }))
}

async fn resume_run(
    State(state): State<StudioState>,
    Path(run_id): Path<String>,
) -> (StatusCode, Json<Value>) {
    match state.engine.resume_run(&run_id).await {
        Ok(output) => shown(&state, json!({ "resumed": true, "output": output })),
        Err(err) => {
            let status = err
                .http_status
                .and_then(|s| StatusCode::from_u16(s).ok())
                .unwrap_or(StatusCode::BAD_REQUEST);
            // A node's message may quote what it was given.
            let message = state.engine.redactor().message(&err.message).into_owned();
            (
                status,
                Json(json!({ "error": err.code, "message": message })),
            )
        }
    }
}
