//! Studio Runs, Metrics & Durable Replay API (`/__blok/runs*`, `/__blok/metrics`, `/__blok/api/runs*`).

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use blok_domain::{BlokError, CODE_RUN_CANCELLED, Principal};
use blok_engine::{
    CODE_RUN_NOT_FOUND, Rerun, RerunAsk, RunStatus, SignalTarget, TraceQuery, TraceRun,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::studio_api::StudioState;
use crate::studio_api::trace_view::trace_view;

#[derive(Debug, Deserialize)]
struct ListRunsQuery {
    workflow: Option<String>,
    ok: Option<bool>,
    limit: Option<u32>,
}

pub fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok/runs", get(list_runs))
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

fn idempotency_key(headers: &HeaderMap) -> Option<String> {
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
async fn start_again(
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
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({ "error": "trace_store_not_configured" })),
        );
    };
    let query = TraceQuery {
        workflow_id: asked.workflow.clone(),
        ok: Some(false),
        limit: RERUN_LOOKS_AT,
        ..TraceQuery::default()
    };
    let failed = match store.query_runs(&query).await {
        Ok(failed) => failed,
        Err(err) => return server_error(&err),
    };
    let ask = RerunAsk {
        key: idempotency_key(&headers).or_else(|| Some("all failed".to_owned())),
        by: principal.map(|Extension(p)| p.subject),
        ..RerunAsk::default()
    };
    let (mut reruns, mut skipped) = (Vec::new(), Vec::new());
    for run in failed.iter().filter(|run| asked.wants(run)) {
        if reruns.len() >= asked.limit.clamp(1, RERUN_MAX) {
            break;
        }
        match start_again(&state, &run.run_id, &ask).await {
            // One an earlier request already ran again.
            Ok(new) if !new.created => {}
            Ok(new) => {
                reruns.push(json!({ "runId": new.record.run_id, "retryOf": run.run_id }));
            }
            Err(err) => skipped.push(json!({ "runId": run.run_id, "error": err.code,
                "message": err.message })),
        }
    }
    (
        StatusCode::OK,
        Json(json!({ "reruns": reruns, "skipped": skipped })),
    )
}

impl RerunFailedBody {
    fn wants(&self, run: &TraceRun) -> bool {
        let code = run.error_code.as_deref();
        code != Some(CODE_RUN_CANCELLED)
            && self
                .code
                .as_deref()
                .is_none_or(|wanted| code == Some(wanted))
            && self.since_ms.is_none_or(|since| run.started_at_ms >= since)
    }
}

fn invalid(message: &str) -> (StatusCode, Json<Value>) {
    let reply = json!({ "error": "invalid_request", "message": message });
    (StatusCode::BAD_REQUEST, Json(reply))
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

async fn list_runs(
    State(state): State<StudioState>,
    Query(q): Query<ListRunsQuery>,
) -> (StatusCode, Json<Value>) {
    let Some(store) = &state.trace_store else {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({ "error": "trace_store_not_configured" })),
        );
    };
    let query = TraceQuery {
        workflow_id: q.workflow,
        ok: q.ok,
        run_id: None,
        limit: q.limit.unwrap_or(50).clamp(1, 500),
        trace_id: None,
    };
    match store.query_runs(&query).await {
        Ok(runs) => shown(&state, json!({ "runs": runs })),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.code, "message": err.message })),
        ),
    }
}

/// Every answer built from stored runs goes out through the engine's redactor: the journal keeps
/// secrets for replay, people and tools see them hidden (ADR 0030).
fn shown(state: &StudioState, mut answer: Value) -> (StatusCode, Json<Value>) {
    state.engine.redactor().redact(&mut answer);
    (StatusCode::OK, Json(answer))
}

async fn get_metrics(State(state): State<StudioState>) -> (StatusCode, Json<Value>) {
    let Some(store) = &state.trace_store else {
        return (
            StatusCode::OK,
            Json(
                json!({ "totalRuns": 0, "succeeded": 0, "failed": 0, "cancelled": 0, "avgDurationMs": 0.0 }),
            ),
        );
    };
    let query = TraceQuery {
        workflow_id: None,
        ok: None,
        run_id: None,
        limit: 1_000,
        trace_id: None,
    };
    match store.query_runs(&query).await {
        Ok(runs) => {
            let total = runs.len();
            let succeeded = runs.iter().filter(|r| r.ok).count();
            let stopped = |r: &&TraceRun| r.error_code.as_deref() == Some(CODE_RUN_CANCELLED);
            let cancelled = runs.iter().filter(stopped).count();
            let failed = total - succeeded - cancelled;
            let sum_ms: f64 = runs.iter().map(|r| r.duration_ms).sum();
            #[allow(clippy::cast_precision_loss)]
            let avg_ms = if total > 0 {
                sum_ms / total as f64
            } else {
                0.0
            };
            (
                StatusCode::OK,
                Json(json!({
                    "totalRuns": total,
                    "succeeded": succeeded,
                    "failed": failed,
                    "cancelled": cancelled,
                    "avgDurationMs": avg_ms,
                })),
            )
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err.code, "message": err.message })),
        ),
    }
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

fn server_error(err: &blok_domain::BlokError) -> (StatusCode, Json<Value>) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": err.code, "message": err.message })),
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
