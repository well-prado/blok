//! `GET /__blok/api/v1/schedules`: each workflow with a cron, when it runs next and how its last
//! run went (BLOK-439).

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use blok_domain::{BlokError, CronTrigger};
use blok_engine::{RunRecord, TraceQuery, TraceRun};
use blok_triggers::{CRON_MARKS, CronJob};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::studio_api::StudioState;

/// Next runs listed when not told, and the most.
const NEXT: usize = 5;
const NEXT_MAX: usize = 100;
/// A run this late was not started by any worker; under it, one may be about to.
const LATE_MS: u64 = 60_000;
/// How many of a workflow's newest runs are searched for one its cron started.
const SCAN: u32 = 50;

type Reply = (StatusCode, Json<Value>);

#[derive(Debug, Deserialize)]
pub(super) struct ScheduleQuery {
    next: Option<usize>,
}

pub(super) async fn list(
    State(state): State<StudioState>,
    Query(q): Query<ScheduleQuery>,
) -> Reply {
    let count = q.next.unwrap_or(NEXT).clamp(1, NEXT_MAX);
    let rows = match rows(&state, count).await {
        Ok(rows) => rows,
        Err(err) => {
            let body = json!({ "error": err.code, "message": err.message });
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(body));
        }
    };
    let mut body = json!({ "schedules": rows, "now": state.clock.now_ms() });
    state.engine.redactor().redact(&mut body);
    (StatusCode::OK, Json(body))
}

/// Each workflow with a cron, with its `count` next times.
pub(super) async fn rows(state: &StudioState, count: usize) -> Result<Vec<Value>, BlokError> {
    let now = state.clock.now_ms();
    let mut rows = Vec::new();
    for (id, workflow) in state.workflows.iter() {
        if let Some(cron) = workflow.trigger.as_ref().and_then(|t| t.cron.as_ref()) {
            rows.push(row(state, (id, cron), count, now).await?);
        }
    }
    Ok(rows)
}

async fn row(
    state: &StudioState,
    (id, cron): (&str, &CronTrigger),
    count: usize,
    now: u64,
) -> Result<Value, BlokError> {
    let zone = cron.timezone.as_deref();
    let job = CronJob::parse(id, &cron.schedule, zone, None, 0)?;
    let handled = handled_through(state, id).await?;
    let due = job.last_due(now);
    let late = due
        .filter(|due| now.saturating_sub(*due) > LATE_MS)
        .filter(|due| handled.is_some_and(|at| at < *due));
    let time = |at: u64| json!({ "at": job.local_time(at), "unixMs": at });
    Ok(json!({
        "workflow": id,
        "schedule": cron.schedule,
        "timezone": job.timezone.name(),
        "next": job.next_runs(now, count).into_iter().map(time).collect::<Vec<_>>(),
        // No worker of this database has looked at it yet.
        "started": handled.is_some(),
        // The run that should have started and did not: no worker is up, or crons are off.
        "late": late.map(time),
        "lastRun": last_run(state, id, handled).await?,
    }))
}

/// The last time of `workflow`'s schedule that a worker took care of.
async fn handled_through(state: &StudioState, workflow: &str) -> Result<Option<u64>, BlokError> {
    let Some(marks) = &state.metadata_store else {
        return Ok(None);
    };
    let mark = marks.get(CRON_MARKS, workflow).await?;
    Ok(mark.and_then(|m| m.value["throughMs"].as_u64()))
}

/// The newest run the cron started: the one of its last tick, else the newest one kept.
async fn last_run(
    state: &StudioState,
    workflow: &str,
    handled: Option<u64>,
) -> Result<Value, BlokError> {
    let id = handled.map(|at| CronJob::run_id(workflow, at));
    if let (Some(journal), Some(id)) = (&state.journal, &id)
        && let Some(run) = journal.get_run(id).await?
    {
        return Ok(durable(&run));
    }
    let Some(traces) = &state.trace_store else {
        return Ok(Value::Null);
    };
    let by_id = TraceQuery {
        run_id: id.clone(),
        limit: 1,
        ..TraceQuery::default()
    };
    if id.is_some()
        && let Some(run) = traces.query_runs(&by_id).await?.first()
    {
        return Ok(plain(run));
    }
    let newest = TraceQuery {
        workflow_id: Some(workflow.to_owned()),
        limit: SCAN,
        ..TraceQuery::default()
    };
    let runs = traces.query_runs(&newest).await?;
    let started = runs.iter().filter(|r| r.run_id.starts_with("cron:"));
    Ok(started
        .max_by_key(|r| r.started_at_ms)
        .map_or(Value::Null, plain))
}

fn durable(run: &RunRecord) -> Value {
    let ended = run.status.has_ended();
    json!({
        "id": run.run_id,
        "status": run.status.as_str(),
        "startedAtMs": run.created_at_ms,
        "durationMs": ended.then(|| run.updated_at_ms.saturating_sub(run.created_at_ms)),
        "error": run.error,
    })
}

fn plain(run: &TraceRun) -> Value {
    json!({
        "id": run.run_id,
        "status": if run.ok { "completed" } else { "failed" },
        "startedAtMs": run.started_at_ms,
        "durationMs": run.duration_ms,
        "error": run.error_code,
    })
}
