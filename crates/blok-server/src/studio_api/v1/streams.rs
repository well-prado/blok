//! `GET /__blok/api/v1/streams*`: each stream with its groups, its records, and moving a group,
//! which says what it would run again before it does (BLOK-439).

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use blok_domain::{BlokError, StreamTrigger, parse_rfc3339_ms};
use blok_engine::SqlGateway;
use blok_engine::streams::{GroupState, Holder, StreamRecord, StreamReset, StreamState, tail};
use blok_engine::streams_move::{apply_move, list_spanning, plan_move};
use blok_engine::streams_tier::{SegmentTier, fetch_spanning};
use blok_triggers::stream::run_id;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::studio_api::StudioState;

/// Records listed when not told, and the most one answer holds.
const RECORDS: u32 = 50;
const RECORDS_MAX: u32 = 500;

type Reply = (StatusCode, Json<Value>);
type OpenTier = Arc<dyn Fn() -> Option<Arc<dyn SegmentTier>> + Send + Sync>;

/// Where the app's streams are.
#[derive(Clone)]
pub struct Streams {
    pub db: Arc<dyn SqlGateway>,
    /// Opens the segment files to read, when the app has them; anew for each request, since the
    /// workers move records into them.
    pub tier: OpenTier,
}

impl std::fmt::Debug for Streams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Streams").finish_non_exhaustive()
    }
}

pub(super) fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok/api/v1/streams", get(list))
        .route("/__blok/api/v1/streams/:stream/records", get(records))
        .route(
            "/__blok/api/v1/streams/:stream/groups/:group/move",
            post(move_group),
        )
}

fn streams(state: &StudioState) -> Result<&Streams, Reply> {
    state.streams.as_ref().ok_or_else(|| {
        let message = "This server has no database to keep streams in.";
        let body = json!({ "error": "streams_not_configured", "message": message });
        (StatusCode::NOT_IMPLEMENTED, Json(body))
    })
}

fn failed(err: &BlokError) -> Reply {
    let status = match err.code.as_str() {
        "invalid_input" | "offset_past_the_end" => StatusCode::BAD_REQUEST,
        "not_found" => StatusCode::NOT_FOUND,
        _ if err.retryable => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    let body = json!({ "error": err.code, "message": err.message });
    (status, Json(body))
}

fn answer(state: &StudioState, result: Result<Value, BlokError>) -> Reply {
    match result {
        Ok(mut body) => {
            state.engine.redactor().redact(&mut body);
            (StatusCode::OK, Json(body))
        }
        Err(err) => failed(&err),
    }
}

async fn list(State(state): State<StudioState>) -> Reply {
    let found = match streams(&state) {
        Ok(found) => found,
        Err(reply) => return reply,
    };
    let tier = (found.tier)();
    let kept = list_spanning(found.db.as_ref(), tier.as_deref()).await;
    let now = state.clock.now_ms();
    answer(
        &state,
        kept.map(|kept| json!({ "streams": rows(&state, &kept), "now": now })),
    )
}

/// The workflows that read each stream, by its name.
fn readers(state: &StudioState) -> BTreeMap<&str, Vec<(&str, &StreamTrigger)>> {
    let mut by: BTreeMap<&str, Vec<(&str, &StreamTrigger)>> = BTreeMap::new();
    for (id, workflow) in state.workflows.iter() {
        if let Some(trigger) = workflow.trigger.as_ref().and_then(|t| t.stream.as_ref()) {
            by.entry(&trigger.name).or_default().push((id, trigger));
        }
    }
    by
}

/// Every stream the database holds, and those a workflow reads that nobody wrote to yet.
fn rows(state: &StudioState, kept: &[StreamState]) -> Vec<Value> {
    let mut readers = readers(state);
    let mut rows: Vec<Value> = kept
        .iter()
        .map(|stream| {
            let by = readers.remove(stream.name.as_str()).unwrap_or_default();
            row(state, stream, &by)
        })
        .collect();
    for (name, by) in readers {
        let empty = StreamState {
            name: name.to_owned(),
            partitions: by
                .iter()
                .filter_map(|(_, t)| t.partitions)
                .max()
                .unwrap_or(1),
            records: 0,
            bytes: 0,
            groups: Vec::new(),
            source: None,
        };
        rows.push(row(state, &empty, &by));
    }
    rows
}

fn row(state: &StudioState, stream: &StreamState, readers: &[(&str, &StreamTrigger)]) -> Value {
    let mut groups: BTreeMap<&str, Vec<&GroupState>> = BTreeMap::new();
    for (_, trigger) in readers {
        groups.entry(&trigger.group).or_default();
    }
    for part in &stream.groups {
        groups.entry(&part.group).or_default().push(part);
    }
    let groups: Vec<Value> = groups
        .into_iter()
        .map(|(name, parts)| {
            let reader = readers.iter().find(|(_, t)| t.group == name);
            json!({
                "group": name,
                "workflow": reader.map(|(id, _)| id),
                "lag": parts.iter().map(|p| p.lag).sum::<u64>(),
                "maxAttempts": reader.and_then(|(_, t)| t.max_attempts),
                "deadStream": reader.filter(|(_, t)| t.max_attempts.is_some()).map(|(_, t)| t.dead_stream()),
                "partitions": parts.iter().map(|p| part(state, &stream.name, p)).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({
        "stream": stream.name,
        "partitions": stream.partitions,
        "records": stream.records,
        "bytes": stream.bytes,
        "source": stream.source,
        "groups": groups,
    })
}

fn part(state: &StudioState, stream: &str, part: &GroupState) -> Value {
    let holder = Holder {
        stream,
        group: &part.group,
        partition: part.partition,
        owner: "",
        replays: part.replays,
    };
    let mut error = part.last_error.clone();
    if let Some(Value::String(message)) = error.as_mut().and_then(|e| e.get_mut("message")) {
        *message = state.engine.redactor().message(message).into_owned();
    }
    json!({
        "partition": part.partition,
        "nextOffset": part.next_offset,
        "head": part.head,
        "lag": part.lag,
        "worker": part.owner,
        "leaseUntilMs": part.lease_until_ms,
        "attempts": part.attempts,
        "error": error,
        // The failing record's run.
        "runId": part.last_error.as_ref().map(|_| run_id(&holder, part.next_offset)),
    })
}

#[derive(Debug, Deserialize)]
struct RecordsQuery {
    partition: Option<u32>,
    /// Read forward from this offset of `partition`, instead of the newest.
    from: Option<u64>,
    limit: Option<u32>,
}

async fn records(
    State(state): State<StudioState>,
    Path(stream): Path<String>,
    Query(q): Query<RecordsQuery>,
) -> Reply {
    let found = match streams(&state) {
        Ok(found) => found,
        Err(reply) => return reply,
    };
    let limit = q.limit.unwrap_or(RECORDS).clamp(1, RECORDS_MAX);
    let read = read_records(found, &stream, &q, limit).await;
    answer(
        &state,
        read.map(|records| json!({ "stream": stream, "records": records, "limit": limit })),
    )
}

async fn read_records(
    found: &Streams,
    stream: &str,
    q: &RecordsQuery,
    limit: u32,
) -> Result<Vec<StreamRecord>, BlokError> {
    let Some(from) = q.from else {
        return tail(found.db.as_ref(), stream, q.partition, limit).await;
    };
    let partition = q.partition.ok_or_else(|| {
        BlokError::invalid_input("An offset is of one partition: send `partition`.", "studio")
    })?;
    let tier = (found.tier)();
    let at = (stream, partition);
    fetch_spanning(found.db.as_ref(), tier.as_deref(), at, from, limit).await
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MoveBody {
    to: To,
    partition: Option<u32>,
    #[serde(default)]
    dry_run: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
enum To {
    Earliest,
    Latest,
    Offset(u64),
    /// RFC 3339.
    Time(String),
}

/// `POST ../groups/:group/move` with `{to, partition?, dryRun?}`: what it does in each partition.
async fn move_group(
    State(state): State<StudioState>,
    Path((stream, group)): Path<(String, String)>,
    body: Bytes,
) -> Reply {
    let found = match streams(&state) {
        Ok(found) => found,
        Err(reply) => return reply,
    };
    let done = moved(found, (&stream, &group), &body, state.clock.now_ms()).await;
    answer(&state, done)
}

async fn moved(
    found: &Streams,
    (stream, group): (&str, &str),
    body: &Bytes,
    now: u64,
) -> Result<Value, BlokError> {
    let asked: MoveBody = serde_json::from_slice(body).map_err(|_| {
        let why = "Send {\"to\": \"earliest\"}, \"latest\", {\"offset\": 12} or {\"time\": \"2026-01-01T00:00:00Z\"}, with an optional \"partition\" and \"dryRun\".";
        BlokError::invalid_input(why, "studio")
    })?;
    let to = match &asked.to {
        To::Earliest => StreamReset::Earliest,
        To::Latest => StreamReset::Latest,
        To::Offset(n) => StreamReset::Offset(*n),
        To::Time(at) => StreamReset::Time(
            parse_rfc3339_ms(at).map_err(|why| BlokError::invalid_input(why, "studio"))?,
        ),
    };
    let tier = (found.tier)();
    let at = (stream, group);
    let moves = plan_move(found.db.as_ref(), tier.as_deref(), at, to, asked.partition).await?;
    if moves.is_empty() {
        return Err(BlokError::new(
            "not_found",
            format!(
                "Group \"{group}\" has no offset in stream \"{stream}\" there; it gets one when its workflow's worker starts."
            ),
            "studio",
            blok_domain::ErrorCategory::Validation,
        ));
    }
    if !asked.dry_run {
        apply_move(found.db.as_ref(), at, &moves, now).await?;
    }
    Ok(json!({
        "stream": stream,
        "group": group,
        "moved": !asked.dry_run,
        "again": moves.iter().map(|m| m.again).sum::<u64>(),
        "skips": moves.iter().map(|m| m.skips).sum::<u64>(),
        "partitions": moves,
    }))
}
