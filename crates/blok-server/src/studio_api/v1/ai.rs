//! `GET /__blok/api/v1/ai/usage`: what models used and cost, by day and workflow (BLOK-424).

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use blok_domain::BlokError;
use blok_engine::{AiDay, AiSpent, AiUsage};
use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::studio_api::StudioState;

/// The most days one answer covers.
const DAYS_MAX: i64 = 400;

#[derive(Debug, Deserialize)]
pub(super) struct Period {
    /// The first day (`2026-12-01`); the first of this month when absent.
    from: Option<String>,
    /// The last day, included; today when absent.
    to: Option<String>,
}

pub(super) async fn usage(
    State(state): State<StudioState>,
    Query(period): Query<Period>,
) -> (StatusCode, Json<Value>) {
    let Some(ai) = state.engine.ai_usage() else {
        let message = "AI usage is kept in the project database, and this app runs without one.";
        return refused(StatusCode::NOT_IMPLEMENTED, "no_database", message);
    };
    let now = i64::try_from(state.clock.now_ms()).unwrap_or(i64::MAX);
    let today = DateTime::<Utc>::from_timestamp_millis(now)
        .unwrap_or_default()
        .date_naive();
    let days = (
        day(period.from.as_deref(), today.with_day(1).unwrap_or(today)),
        day(period.to.as_deref(), today),
    );
    let (Some(from), Some(to)) = days else {
        let message = "from and to are days, as 2026-12-01.";
        return refused(StatusCode::BAD_REQUEST, "invalid_input", message);
    };
    if from > to || (to - from).num_days() >= DAYS_MAX {
        let message = "from comes before to, at most 400 days earlier.";
        return refused(StatusCode::BAD_REQUEST, "invalid_input", message);
    }
    match read(ai, from, to).await {
        Ok(answer) => (StatusCode::OK, Json(answer)),
        Err(err) => refused(StatusCode::INTERNAL_SERVER_ERROR, &err.code, &err.message),
    }
}

async fn read(ai: &AiUsage, from: NaiveDate, to: NaiveDate) -> Result<Value, BlokError> {
    let days = ai.days(midnight(from), midnight(to)).await?;
    let limits = ai.limits().await?;
    let limits = limits.iter().map(|limit| {
        json!({
            "name": limit.name, "limitNanos": limit.limit_nanos, "spentNanos": limit.spent_nanos,
            "warns": limit.warns, "spent": limit.spent_nanos >= limit.limit_nanos,
        })
    });
    Ok(json!({
        "from": from.to_string(),
        "to": to.to_string(),
        "days": days.iter().map(of_day).collect::<Vec<_>>(),
        "limits": limits.collect::<Vec<_>>(),
    }))
}

fn of_day(line: &AiDay) -> Value {
    let day = DateTime::<Utc>::from_timestamp_millis(line.day_ms).unwrap_or_default();
    let mut out = spent(&line.spent);
    out["day"] = json!(day.date_naive().to_string());
    out["workflow"] = json!(line.workflow_id);
    out["node"] = json!(line.node);
    out["model"] = json!(line.model);
    out["connection"] = json!(line.connection);
    out
}

/// What one run used, by model; empty when it called none.
pub(super) async fn of_run(state: &StudioState, run_id: &str) -> Result<Value, BlokError> {
    let Some(ai) = state.engine.ai_usage() else {
        return Ok(json!([]));
    };
    let models = ai.run(run_id).await?;
    let line = |(model, used): &(String, AiSpent)| {
        let mut out = spent(used);
        out["model"] = json!(model);
        out
    };
    Ok(models.iter().map(line).collect())
}

fn spent(of: &AiSpent) -> Value {
    json!({
        "calls": of.calls,
        "input": of.tokens.input,
        "output": of.tokens.output,
        "cacheRead": of.tokens.cache_read,
        "cacheWrite": of.tokens.cache_write,
        "costNanos": of.cost_nanos,
        // Calls to a model without a price: their cost is not in costNanos.
        "unpricedCalls": of.unpriced_calls,
    })
}

fn day(text: Option<&str>, or: NaiveDate) -> Option<NaiveDate> {
    text.map_or(Some(or), |text| {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()
    })
}

fn midnight(day: NaiveDate) -> i64 {
    day.and_time(NaiveTime::MIN).and_utc().timestamp_millis()
}

fn refused(status: StatusCode, code: &str, message: &str) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "error": code, "message": message })))
}
