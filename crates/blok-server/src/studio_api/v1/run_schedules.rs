//! `GET /__blok/api/v1/runs/schedules` (BLOK-589): what each schedule ran, joined. A cron of every
//! second fills a list of runs with itself; `GET /runs?startedBy=!cron` is the list without them.

use axum::extract::{Query, State};
use blok_domain::BlokError;
use blok_engine::{RunSearch, TraceStore};
use serde::Deserialize;
use serde_json::{Value, json};

use super::runs::page;
use crate::studio_api::StudioState;
use crate::studio_api::run_filter::{Answer, invalid, no_history, server_error, shown};

const HOUR_MS: u64 = 3_600_000;
const DAY_MS: u64 = 24 * HOUR_MS;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Since {
    /// When the caller's day began; 24 hours ago when absent, and at most.
    day_ms: Option<u64>,
}

pub(super) async fn list(State(state): State<StudioState>, since: Option<Query<Since>>) -> Answer {
    let Some(store) = &state.trace_store else {
        return no_history();
    };
    let Some(Query(since)) = since else {
        return invalid("\"dayMs\" is when the day began, in ms since 1970.");
    };
    let mut joined = Vec::new();
    for (id, workflow) in state.workflows.iter() {
        if workflow.trigger.as_ref().is_none_or(|t| t.cron.is_none()) {
            continue;
        }
        match of_schedule(&state, store.as_ref(), id, since.day_ms).await {
            Ok(one) => joined.extend(one),
            Err(err) => return server_error(&err),
        }
    }
    shown(&state, json!({ "schedules": joined }))
}

/// The newest run of a schedule, and how many times it ran in the last hour, or today when that
/// was once or never.
async fn of_schedule(
    state: &StudioState,
    store: &dyn TraceStore,
    workflow: &str,
    day_ms: Option<u64>,
) -> Result<Option<Value>, BlokError> {
    let now_ms = state.clock.now_ms();
    let mut search = RunSearch {
        workflow_id: Some(workflow.to_owned()),
        started_by: Some("cron".to_owned()),
        limit: 1,
        now_ms,
        ..RunSearch::default()
    };
    let newest = page(state, store, &search, true).await?;
    let Some(run) = newest["runs"].get(0) else {
        return Ok(None);
    };
    let oldest = now_ms.saturating_sub(DAY_MS);
    let day = day_ms.map_or(oldest, |day| day.clamp(oldest, now_ms));
    let mut answer = json!({ "run": run });
    for (window, since) in [("hour", now_ms.saturating_sub(HOUR_MS)), ("day", day)] {
        search.since_ms = Some(since);
        let counts = store.count_runs(&search).await?;
        let times: u64 = counts.values().sum();
        let failed = counts.iter().filter(|(state, _)| state.is_failure());
        let failed: u64 = failed.map(|(_, many)| many).sum();
        answer["window"] = json!(window);
        answer["times"] = json!(times);
        answer["failed"] = json!(failed);
        if times > 1 {
            break;
        }
    }
    Ok(Some(answer))
}
