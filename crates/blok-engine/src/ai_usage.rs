//! What AI models use and cost (BLOK-424, ADR 0077). Each call a model node makes adds its tokens
//! to the project database, by day, run, workflow, node, model and connection, with what they cost
//! at the prices of blok.json `ai`. Before a call the limits its workflow spends from are read; one
//! that is spent stops the call before anything is sent.
//!
//! It is counted once the node answered, each try that did: a call that failed says no usage. Calls
//! already on their way when a limit is reached still end, so a limit may be passed by them.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use blok_domain::{AiConfig, AiLimit, AiTokens, BlokError, ErrorCategory, reports_ai_usage};
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use serde_json::{Map, Value, json};

use crate::layers::{Next, StepCall, StepFailure, StepLayer, StepOutcome};
use crate::ports::{Clock, SqlGateway, SqlStatement};
use crate::stdlib_db::{cell, statement};
use crate::telling::{Measure, MeasureKind};

const DAY_MS: i64 = 86_400_000;

const ADD_TO_DAY: &str = "INSERT INTO blok_ai_usage (day_ms, workflow_id, node, model, connection,
        calls, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, cost_nanos, unpriced_calls)
    VALUES ($1, $2, $3, $4, $5, 1, $6, $7, $8, $9, $10, $11)
    ON CONFLICT (day_ms, workflow_id, node, model, connection) DO UPDATE SET
        calls = blok_ai_usage.calls + 1,
        input_tokens = blok_ai_usage.input_tokens + excluded.input_tokens,
        output_tokens = blok_ai_usage.output_tokens + excluded.output_tokens,
        cache_read_tokens = blok_ai_usage.cache_read_tokens + excluded.cache_read_tokens,
        cache_write_tokens = blok_ai_usage.cache_write_tokens + excluded.cache_write_tokens,
        cost_nanos = blok_ai_usage.cost_nanos + excluded.cost_nanos,
        unpriced_calls = blok_ai_usage.unpriced_calls + excluded.unpriced_calls";

const ADD_TO_RUN: &str = "INSERT INTO blok_ai_run_usage (run_id, model, calls, input_tokens,
        output_tokens, cache_read_tokens, cache_write_tokens, cost_nanos, unpriced_calls, at_ms)
    VALUES ($1, $2, 1, $3, $4, $5, $6, $7, $8, $9)
    ON CONFLICT (run_id, model) DO UPDATE SET
        calls = blok_ai_run_usage.calls + 1,
        input_tokens = blok_ai_run_usage.input_tokens + excluded.input_tokens,
        output_tokens = blok_ai_run_usage.output_tokens + excluded.output_tokens,
        cache_read_tokens = blok_ai_run_usage.cache_read_tokens + excluded.cache_read_tokens,
        cache_write_tokens = blok_ai_run_usage.cache_write_tokens + excluded.cache_write_tokens,
        cost_nanos = blok_ai_run_usage.cost_nanos + excluded.cost_nanos,
        unpriced_calls = blok_ai_run_usage.unpriced_calls + excluded.unpriced_calls,
        at_ms = excluded.at_ms";

const OF_DAYS: &str = "SELECT day_ms, workflow_id, node, model, connection, calls, input_tokens,
        output_tokens, cache_read_tokens, cache_write_tokens, cost_nanos, unpriced_calls
    FROM blok_ai_usage WHERE day_ms >= $1 AND day_ms <= $2
    ORDER BY day_ms, workflow_id, node, model, connection";

const OF_RUN: &str = "SELECT model, calls, input_tokens, output_tokens, cache_read_tokens,
        cache_write_tokens, cost_nanos, unpriced_calls
    FROM blok_ai_run_usage WHERE run_id = $1 ORDER BY model";

const SPENT: &str = "SELECT workflow_id, CAST(SUM(cost_nanos) AS BIGINT) AS spent
    FROM blok_ai_usage WHERE day_ms >= $1 GROUP BY workflow_id";

/// Tokens, calls and cost: of a day, a run or a sum of them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AiSpent {
    pub calls: i64,
    pub tokens: AiTokens,
    /// Billionths of the currency the prices are in.
    pub cost_nanos: i64,
    /// Calls to a model without a price, so not in the cost.
    pub unpriced_calls: i64,
}

/// One line of the usage by day.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiDay {
    pub day_ms: i64,
    /// The workflow of the run, not of a workflow it called as a step.
    pub workflow_id: String,
    pub node: String,
    pub model: String,
    /// `""` for a node without one.
    pub connection: String,
    pub spent: AiSpent,
}

/// What a limit has left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiLimitState {
    pub name: String,
    pub limit_nanos: i64,
    pub spent_nanos: i64,
    pub warns: bool,
}

/// The app's AI usage: what the layer writes and Studio reads.
pub struct AiUsage {
    config: AiConfig,
    sql: Arc<dyn SqlGateway>,
    clock: Arc<dyn Clock>,
    /// The last statement failed: one log line when the database goes and none until it is back.
    down: AtomicBool,
    /// The month each limit was last warned about, so a process says it once.
    warned: Mutex<BTreeMap<String, i64>>,
}

impl std::fmt::Debug for AiUsage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiUsage")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

/// Where a call's usage goes.
struct Call {
    workflow: String,
    run: Option<String>,
    node: String,
    connection: String,
    /// The model the step asked for.
    asked: String,
}

impl Call {
    fn of(req: &StepCall) -> Self {
        let options = &req.options;
        let connect = req.contract.connections.keys();
        let mut connect = connect.filter_map(|handle| options.connect.get(handle));
        Self {
            workflow: options
                .plan
                .as_ref()
                .map(|plan| plan.root().to_owned())
                .unwrap_or_default(),
            run: options.run_id.clone(),
            node: req.contract.id.clone(),
            connection: connect.next().cloned().unwrap_or_default(),
            asked: text(req.input.get("model")).to_owned(),
        }
    }
}

impl AiUsage {
    pub(crate) fn new(config: AiConfig, sql: Arc<dyn SqlGateway>, clock: Arc<dyn Clock>) -> Self {
        Self {
            config,
            sql,
            clock,
            down: AtomicBool::new(false),
            warned: Mutex::default(),
        }
    }

    /// Usage of the days from `from_ms` to `to_ms`, both included (UTC).
    pub async fn days(&self, from_ms: i64, to_ms: i64) -> Result<Vec<AiDay>, BlokError> {
        let of = vec![json!(day_of(from_ms)), json!(day_of(to_ms))];
        let rows = self.rows(statement(OF_DAYS, of)).await?;
        let line = |row: &Map<String, Value>| AiDay {
            day_ms: cell(row, "day_ms").unwrap_or(0),
            workflow_id: text(row.get("workflow_id")).to_owned(),
            node: text(row.get("node")).to_owned(),
            model: text(row.get("model")).to_owned(),
            connection: text(row.get("connection")).to_owned(),
            spent: spent_in(row),
        };
        Ok(rows.iter().map(line).collect())
    }

    /// What one run used, by model.
    pub async fn run(&self, run_id: &str) -> Result<Vec<(String, AiSpent)>, BlokError> {
        let rows = self.rows(statement(OF_RUN, vec![json!(run_id)])).await?;
        let line = |row: &Map<String, Value>| (text(row.get("model")).to_owned(), spent_in(row));
        Ok(rows.iter().map(line).collect())
    }

    /// Every limit with what was spent from it this month.
    pub async fn limits(&self) -> Result<Vec<AiLimitState>, BlokError> {
        if self.config.limits.is_empty() {
            return Ok(Vec::new());
        }
        let month = month_of(self.now());
        let by_workflow = self.spent_since(month).await?;
        let states = self.config.limits.iter();
        Ok(states
            .map(|(name, limit)| state(name, limit, &by_workflow))
            .collect())
    }

    async fn spent_since(&self, month: i64) -> Result<Vec<(String, i64)>, BlokError> {
        let rows = self.rows(statement(SPENT, vec![json!(month)])).await?;
        let line = |row: &Map<String, Value>| {
            let id = text(row.get("workflow_id")).to_owned();
            (id, cell(row, "spent").unwrap_or(0))
        };
        Ok(rows.iter().map(line).collect())
    }

    async fn rows(&self, one: SqlStatement) -> Result<Vec<Map<String, Value>>, BlokError> {
        let mut done = self.sql.run(&[one]).await?;
        Ok(done.pop().map(|result| result.rows).unwrap_or_default())
    }

    fn now(&self) -> i64 {
        crate::stdlib_db::now(self.clock.now_ms())
    }

    /// The error of a call that may not be made: a limit of its workflow is spent, or counts money
    /// and the model has no price. While the database does not answer calls go on, uncounted.
    async fn refuses(&self, call: &Call, req: &StepCall) -> Option<BlokError> {
        let mut limits = self.config.limits_of(&call.workflow).peekable();
        limits.peek()?;
        let now = self.now();
        if !call.asked.is_empty() && self.config.price(&call.asked, &day_text(now)).is_none() {
            let name = limits.peek().map_or("", |(name, _)| name);
            return Some(unpriced(call, name));
        }
        let month = month_of(now);
        let by_workflow = match self.spent_since(month).await {
            Ok(spent) => spent,
            Err(err) => {
                self.gone(&err, req);
                return None;
            }
        };
        self.down.store(false, Ordering::Relaxed);
        for (name, limit) in limits {
            let state = state(name, limit, &by_workflow);
            Self::measure_limit(&state, req);
            if state.spent_nanos >= state.limit_nanos {
                return Some(exceeded(&state, &call.node, month));
            }
            if state.warns && self.first_warning(name, month) {
                req.log.error(&format!(
                    "AI limit \"{name}\" (blok.json ai.limits): {} of {} spent this month. At {} no call to a model is made.",
                    money(state.spent_nanos), money(state.limit_nanos), money(state.limit_nanos)
                ));
            }
        }
        None
    }

    async fn count(&self, call: &Call, output: &Value, req: &Told<'_>) {
        let Some(tokens) = output.get("usage").and_then(AiTokens::of) else {
            return;
        };
        let now = self.now();
        let day = day_text(now);
        let said = text(output.get("model"));
        // The name the provider answers is the exact one; the price may be under the one asked.
        let price = [said, &call.asked].into_iter();
        let mut price = price.filter(|model| !model.is_empty());
        let price = price.find_map(|model| self.config.price(model, &day));
        let model = [said, &call.asked, "unknown"];
        let model = model.into_iter().find(|name| !name.is_empty());
        let model = model.unwrap_or_default();
        let cost = price.map(|price| price.cost(tokens));
        let used = [
            json!(tokens.input),
            json!(tokens.output),
            json!(tokens.cache_read),
            json!(tokens.cache_write),
            json!(cost.unwrap_or(0)),
            json!(i64::from(cost.is_none())),
        ];
        let mut of_day = vec![
            json!(day_of(now)),
            json!(call.workflow),
            json!(call.node),
            json!(model),
            json!(call.connection),
        ];
        of_day.extend(used.clone());
        let mut adds = vec![statement(ADD_TO_DAY, of_day)];
        if let Some(run) = &call.run {
            let mut of_run = vec![json!(run), json!(model)];
            of_run.extend(used);
            of_run.push(json!(now));
            adds.push(statement(ADD_TO_RUN, of_run));
        }
        measure_call(call, model, (tokens, cost), req.metrics);
        if let Err(err) = self.sql.run(&adds).await
            && !self.down.swap(true, Ordering::Relaxed)
        {
            req.log.error(&lost(&err));
        }
    }

    fn gone(&self, err: &BlokError, req: &StepCall) {
        if !self.down.swap(true, Ordering::Relaxed) {
            req.log.error(&lost(err));
        }
    }

    fn first_warning(&self, name: &str, month: i64) -> bool {
        let mut warned = self.warned.lock().unwrap_or_else(PoisonError::into_inner);
        warned.insert(name.to_owned(), month) != Some(month)
    }

    #[allow(clippy::cast_precision_loss)] // a share for a gauge
    fn measure_limit(state: &AiLimitState, req: &StepCall) {
        let _ = req.metrics.measure(Measure {
            kind: MeasureKind::Gauge,
            name: "ai_limit_used".to_owned(),
            value: state.spent_nanos as f64 / state.limit_nanos.max(1) as f64,
            labels: vec![("limit".to_owned(), state.name.clone())],
        });
    }
}

/// Where a call says what happened, kept while the call itself moves on to the node.
struct Told<'a> {
    log: &'a dyn crate::ports::Logger,
    metrics: &'a dyn crate::ports::SpanSink,
}

/// Counts what each try of a model node used, and refuses one its workflow's limits do not allow.
pub(crate) struct AiUsageLayer(pub(crate) Arc<AiUsage>);

#[async_trait]
impl StepLayer for AiUsageLayer {
    fn applies(&self, req: &StepCall) -> bool {
        reports_ai_usage(&req.contract)
    }

    async fn call(&self, req: StepCall, next: Next<'_>) -> Result<StepOutcome, StepFailure> {
        let call = Call::of(&req);
        if let Some(error) = self.0.refuses(&call, &req).await {
            return Err(StepFailure { error, attempts: 1 });
        }
        let (log, metrics) = (Arc::clone(&req.log), Arc::clone(&req.metrics));
        let outcome = next.run(req).await?;
        let told = Told {
            log: log.as_ref(),
            metrics: metrics.as_ref(),
        };
        self.0.count(&call, &outcome.output, &told).await;
        Ok(outcome)
    }
}

fn state(name: &str, limit: &AiLimit, by_workflow: &[(String, i64)]) -> AiLimitState {
    let counted = by_workflow.iter().filter(|(id, _)| limit.counts(id));
    let spent = counted.fold(0_i64, |sum, (_, nanos)| sum.saturating_add(*nanos));
    let limit_nanos = limit.nanos();
    AiLimitState {
        name: name.to_owned(),
        limit_nanos,
        spent_nanos: spent,
        warns: share_of(limit_nanos, limit.warn_share()) <= spent,
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)] // a share of a bounded sum
fn share_of(nanos: i64, share: f64) -> i64 {
    (nanos as f64 * share) as i64
}

#[allow(clippy::cast_precision_loss)] // metrics are floats
fn measure_call(
    call: &Call,
    model: &str,
    (tokens, cost): (AiTokens, Option<i64>),
    metrics: &dyn crate::ports::SpanSink,
) {
    let add = |name: &str, value: f64, kind: Option<&str>| {
        let mut labels = Vec::with_capacity(3);
        labels.extend(kind.map(|kind| ("kind".to_owned(), kind.to_owned())));
        labels.push(("model".to_owned(), model.to_owned()));
        labels.push(("workflow".to_owned(), call.workflow.clone()));
        let _ = metrics.measure(Measure {
            kind: MeasureKind::Count,
            name: name.to_owned(),
            value,
            labels,
        });
    };
    for (kind, n) in [
        ("input", tokens.input),
        ("output", tokens.output),
        ("cache_read", tokens.cache_read),
        ("cache_write", tokens.cache_write),
    ] {
        if n > 0 {
            add("ai_tokens", n as f64, Some(kind));
        }
    }
    if let Some(nanos) = cost {
        add("ai_cost", nanos as f64 / 1e9, None);
    }
}

fn lost(err: &BlokError) -> String {
    format!(
        "AI usage could not be counted ({}); calls go on uncounted, and no limit holds, until the database answers.",
        err.code
    )
}

fn unpriced(call: &Call, limit: &str) -> BlokError {
    BlokError::new(
        "ai_price_missing",
        format!(
            "The model \"{}\" has no price in blok.json ai.prices, so the limit \"{limit}\" cannot count it. Nothing was sent.",
            call.asked
        ),
        &call.node,
        ErrorCategory::Configuration,
    )
    .with_http_status(503)
}

/// 503, since it is the app that ran out of money, not the caller that sent too much. Not
/// retryable: the next month is no time to wait for.
fn exceeded(state: &AiLimitState, node: &str, month: i64) -> BlokError {
    let next = next_month(month);
    BlokError::new(
        "budget_exceeded",
        format!(
            "The AI limit \"{}\" (blok.json ai.limits) is spent: {} of {} this month. It starts again on {}. Nothing was sent.",
            state.name,
            money(state.spent_nanos),
            money(state.limit_nanos),
            day_text(next)
        ),
        node,
        ErrorCategory::RateLimit,
    )
    .with_retryable(false)
    .with_http_status(503)
    .with_details(json!({
        "limit": state.name,
        "spentNanos": state.spent_nanos,
        "limitNanos": state.limit_nanos,
        "resetsAt": crate::stdlib_db::iso_ms(next),
    }))
}

fn spent_in(row: &Map<String, Value>) -> AiSpent {
    let read = |column| cell(row, column).unwrap_or(0);
    AiSpent {
        calls: read("calls"),
        tokens: AiTokens {
            input: read("input_tokens"),
            output: read("output_tokens"),
            cache_read: read("cache_read_tokens"),
            cache_write: read("cache_write_tokens"),
        },
        cost_nanos: read("cost_nanos"),
        unpriced_calls: read("unpriced_calls"),
    }
}

fn text(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or_default()
}

/// Billionths as an amount with two decimals, or as many as a small one needs.
fn money(nanos: i64) -> String {
    let (whole, rest) = (nanos / 1_000_000_000, nanos % 1_000_000_000);
    let decimals = format!("{rest:09}");
    let shown = decimals.trim_end_matches('0');
    format!("{whole}.{shown:0<2}")
}

fn day_of(ms: i64) -> i64 {
    ms - ms.rem_euclid(DAY_MS)
}

pub(crate) fn day_text(ms: i64) -> String {
    let at = DateTime::<Utc>::from_timestamp_millis(ms).unwrap_or_default();
    at.format("%Y-%m-%d").to_string()
}

fn month_of(ms: i64) -> i64 {
    let at = DateTime::<Utc>::from_timestamp_millis(ms).unwrap_or_default();
    first_of(at.year(), at.month())
}

fn next_month(month: i64) -> i64 {
    // 32 days after the first of a month is always in the next one.
    month_of(month.saturating_add(32 * DAY_MS))
}

fn first_of(year: i32, month: u32) -> i64 {
    let day = NaiveDate::from_ymd_opt(year, month, 1).unwrap_or_default();
    day.and_time(chrono::NaiveTime::MIN)
        .and_utc()
        .timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn months_begin_and_end_in_utc() {
        let ms =
            |text: &str| DateTime::parse_from_rfc3339(text).map_or(0, |at| at.timestamp_millis());
        let december = ms("2026-12-01T00:00:00Z");
        assert_eq!(month_of(ms("2026-12-26T19:00:00Z")), december);
        assert_eq!(month_of(ms("2026-12-31T23:59:59Z")), december);
        assert_eq!(next_month(december), ms("2027-01-01T00:00:00Z"));
        assert_eq!(day_text(day_of(ms("2026-12-26T19:00:00Z"))), "2026-12-26");
    }

    #[test]
    fn money_shows_what_there_is() {
        for (nanos, shown) in [
            (0, "0.00"),
            (50_000_000_000, "50.00"),
            (1_500_000_000, "1.50"),
            (10_500_000, "0.0105"),
        ] {
            assert_eq!(money(nanos), shown);
        }
    }
}
