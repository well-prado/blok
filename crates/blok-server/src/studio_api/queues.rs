//! Studio Queues API (CLOUD-6): each queue's depth, throughput and dead letters, and putting dead
//! letters back (`/__blok/api/queues*`). It reads what `blokctl queue ls|dead|retry` reads (queue
//! model 2, ADR 0051); every payload and error goes out through the engine's redactor (ADR 0030).

use std::collections::{BTreeMap, BTreeSet};

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use blok_domain::{BlokError, QueueTrigger};
use blok_engine::{DeadLetter, DispatchStore, QueueStats, TraceQuery};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::studio_api::StudioState;

/// The window the rate is averaged over.
pub const RATE_WINDOW_MS: u64 = 5 * 60 * 1_000;
/// How many recent runs of a consumer the rate is counted from.
const RATE_SCAN: u32 = 1_000;
/// Dead letters listed when not told.
const DEAD_LIMIT: u32 = 50;
/// The most dead letters one listing returns.
const DEAD_MAX: u32 = 500;

pub(super) type Reply = (StatusCode, Json<Value>);

pub fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok/api/queues", get(list_queues))
        .route("/__blok/api/queues/:queue/dead", get(list_dead))
        .route("/__blok/api/queues/:queue/retry", post(retry_dead))
}

/// What a queue trigger of the app says about one queue.
#[derive(Debug, Default)]
struct Declared {
    consumers: Vec<String>,
    dead_letter: bool,
    max_attempts: Option<u32>,
    concurrency: Option<usize>,
}

/// The queues the app's workflows consume, by name.
fn declared_queues(state: &StudioState) -> BTreeMap<String, Declared> {
    let mut by: BTreeMap<String, Declared> = BTreeMap::new();
    let triggers = state.workflows.iter().filter_map(|(id, wf)| {
        let trigger: &QueueTrigger = wf.trigger.as_ref()?.queue.as_ref()?;
        Some((id, trigger))
    });
    for (id, trigger) in triggers {
        let entry = by.entry(trigger.name.clone()).or_default();
        entry.consumers.push(id.clone());
        entry.dead_letter |= trigger.dead_letter || trigger.fair;
        entry.max_attempts = entry.max_attempts.or(trigger.max_attempts);
        entry.concurrency = entry.concurrency.or(trigger.concurrency);
    }
    by
}

fn no_store() -> Reply {
    let message = "This server has no queue store (run `blokctl dev` or `serve` with a database).";
    let body = json!({ "error": "dispatch_store_not_configured", "message": message });
    (StatusCode::NOT_IMPLEMENTED, Json(body))
}

fn failed(err: &BlokError) -> Reply {
    let body = json!({ "error": err.code, "message": err.message });
    (StatusCode::INTERNAL_SERVER_ERROR, Json(body))
}

/// `GET /__blok/api/queues`: every queue that holds a message or that a workflow consumes.
pub(super) async fn list_queues(State(state): State<StudioState>) -> Reply {
    let Some(store) = &state.dispatch_store else {
        return no_store();
    };
    let now = state.clock.now_ms();
    let held = match store.queue_stats(now).await {
        Ok(held) => held,
        Err(err) => return failed(&err),
    };
    let mut declared = declared_queues(&state);
    let mut by: BTreeMap<String, QueueStats> =
        held.into_iter().map(|s| (s.queue.clone(), s)).collect();
    for name in declared.keys() {
        by.entry(name.clone()).or_insert_with(|| QueueStats {
            queue: name.clone(),
            ..QueueStats::default()
        });
    }
    let mut queues = Vec::with_capacity(by.len());
    for (name, counts) in by {
        let found = declared.remove(&name).unwrap_or_default();
        let rate = rate(&state, &found.consumers, now).await;
        queues.push(queue_row(&counts, &found, &rate));
    }
    let body = json!({ "queues": queues, "rateWindowMs": RATE_WINDOW_MS, "now": now });
    (StatusCode::OK, Json(body))
}

fn queue_row(stats: &QueueStats, declared: &Declared, rate: &Value) -> Value {
    json!({
        "queue": stats.queue,
        "ready": stats.ready,
        "delayed": stats.delayed,
        "running": stats.running,
        "dead": stats.dead,
        "depth": stats.ready + stats.delayed,
        "oldestReadyMs": stats.oldest_ready_ms,
        "consumers": declared.consumers,
        "deadLetter": declared.dead_letter,
        "maxAttempts": declared.max_attempts,
        "concurrency": declared.concurrency,
        "rate": rate,
    })
}

/// Runs of the queue's consumers that started in the last [`RATE_WINDOW_MS`], from the trace
/// store: `{processed, failed, perMinute}`, or null with no consumer or no trace store.
async fn rate(state: &StudioState, consumers: &[String], now: u64) -> Value {
    let Some(traces) = &state.trace_store else {
        return Value::Null;
    };
    if consumers.is_empty() {
        return Value::Null;
    }
    let since = now.saturating_sub(RATE_WINDOW_MS);
    let (mut processed, mut failed) = (0_u64, 0_u64);
    for workflow in consumers {
        let query = TraceQuery {
            workflow_id: Some(workflow.clone()),
            ok: None,
            run_id: None,
            trace_id: None,
            limit: RATE_SCAN,
        };
        let Ok(runs) = traces.query_runs(&query).await else {
            return Value::Null;
        };
        for run in runs.iter().filter(|r| r.started_at_ms >= since) {
            processed += 1;
            failed += u64::from(!run.ok);
        }
    }
    #[allow(clippy::cast_precision_loss)]
    let per_minute = processed as f64 * 60_000.0 / RATE_WINDOW_MS as f64;
    json!({ "processed": processed, "failed": failed, "perMinute": per_minute })
}

#[derive(Debug, Deserialize)]
pub(super) struct DeadQuery {
    limit: Option<u32>,
}

/// `GET /__blok/api/queues/:queue/dead?limit=N`: its newest dead letters, redacted.
pub(super) async fn list_dead(
    State(state): State<StudioState>,
    Path(queue): Path<String>,
    Query(q): Query<DeadQuery>,
) -> Reply {
    dead_of(&state, Some(&queue), q.limit).await
}

/// The newest dead letters, redacted, of one queue or of all.
pub(super) async fn dead_of(state: &StudioState, queue: Option<&str>, limit: Option<u32>) -> Reply {
    let Some(store) = &state.dispatch_store else {
        return no_store();
    };
    let limit = limit.unwrap_or(DEAD_LIMIT).clamp(1, DEAD_MAX);
    match store.dead_letters(queue, limit).await {
        Ok(dead) => {
            let rows: Vec<Value> = dead.iter().map(|d| dead_row(state, d)).collect();
            let mut body = json!({ "queue": queue, "dead": rows, "limit": limit });
            state.engine.redactor().redact(&mut body);
            (StatusCode::OK, Json(body))
        }
        Err(err) => failed(&err),
    }
}

fn dead_row(state: &StudioState, dead: &DeadLetter) -> Value {
    let mut error = dead.error.clone();
    if let Some(Value::String(message)) = error.as_mut().and_then(|e| e.get_mut("message")) {
        *message = state.engine.redactor().message(message).into_owned();
    }
    json!({
        "id": dead.item.id,
        "queue": dead.item.queue,
        // The run its tries made, for `/v1/runs/<id>`.
        "runId": format!("job:{}", dead.item.id),
        "reason": dead.reason.as_str(),
        "error": error,
        "attempts": dead.item.attempts,
        "maxAttempts": dead.item.max_attempts,
        "priority": dead.item.priority,
        "payload": dead.item.payload,
        "createdAtMs": dead.item.created_at_ms,
        "deadAtMs": dead.dead_at_ms,
    })
}

#[derive(Debug, Default, Deserialize)]
struct RetryBody {
    #[serde(default)]
    ids: Vec<String>,
    #[serde(default)]
    all: bool,
}

/// `POST /__blok/api/queues/:queue/retry` with `{ids: [..]}` or `{all: true}`: each dead letter
/// of the queue goes back on it as a new message (attempts 0, due now), as `blokctl queue retry`.
pub(super) async fn retry_dead(
    State(state): State<StudioState>,
    Path(queue): Path<String>,
    body: Bytes,
) -> Reply {
    let Some(store) = &state.dispatch_store else {
        return no_store();
    };
    let wanted = match serde_json::from_slice::<RetryBody>(&body) {
        Ok(body) if body.all || !body.ids.is_empty() => body,
        _ => {
            let message = "Send {\"ids\": [..]} or {\"all\": true}: the dead letters to retry.";
            let reply = json!({ "error": "invalid_request", "message": message });
            return (StatusCode::BAD_REQUEST, Json(reply));
        }
    };
    let now = state.clock.now_ms();
    match redrive(store.as_ref(), &queue, &wanted, now).await {
        Ok((retried, missing)) => {
            let body = json!({ "queue": queue, "retried": retried, "missing": missing });
            (StatusCode::OK, Json(body))
        }
        Err(err) => failed(&err),
    }
}

/// Puts back the dead letters of `queue` that `wanted` names; ids that are not among them come
/// back as missing, so a retry from one queue's page never moves another queue's message.
async fn redrive(
    store: &dyn DispatchStore,
    queue: &str,
    wanted: &RetryBody,
    now: u64,
) -> Result<(usize, Vec<String>), BlokError> {
    let dead: BTreeSet<String> = store
        .dead_letters(Some(queue), u32::MAX)
        .await?
        .into_iter()
        .map(|d| d.item.id)
        .collect();
    let ids: Vec<String> = if wanted.all {
        dead.iter().cloned().collect()
    } else {
        wanted.ids.clone()
    };
    let (mut retried, mut missing) = (0, Vec::new());
    for id in ids {
        if dead.contains(&id) && store.redrive(&id, now).await? {
            retried += 1;
        } else {
            missing.push(id);
        }
    }
    Ok((retried, missing))
}
