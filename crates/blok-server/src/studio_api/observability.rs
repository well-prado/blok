//! Studio's API on BLOK's own observability (`blokctl obs add metrics|logging|alerting --backend
//! blok`): the Prometheus query API subset of ADR 0047, the log search of ADR 0048, and the
//! alerts with their silences. The contract is in `docs/guides/own-observability.md`; a server
//! without a backend answers 404 on its routes, which Studio shows as "not enabled".

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Extension, Json, Router};
use blok_alerting::{AlertStore, Matcher, Silence, alert_views, put_silence};
use blok_domain::{BlokError, Principal};
use blok_engine::studio_access::Permission;
use blok_engine::studio_asks::StudioAnswer;
use blok_promql::{Engine, Part, When};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::otlp_ingest::Taken;
use crate::studio_api::StudioState;
use crate::studio_api::access::Caller;
use crate::studio_api::fleet::{Fleet, Heard, Keeps, one_count, one_search, unavailable};
use crate::studio_api::fleet_rules::parts_of;
use crate::studio_api::gate::PanelLines;
use crate::studio_api::run_numbers::{NoCount, RunNumbers};

/// The lines a log search returns when not told.
const LOG_LIMIT: usize = 200;
/// The most lines one log search returns.
const LOG_MAX: usize = 5_000;
/// The values of `by` a log count answers with when not told, and at most.
const GROUPS: usize = 20;
const GROUPS_MAX: usize = 100;
/// How long a silence without `endsAt` lasts.
const SILENCE_MS: i64 = 2 * 3_600_000;

/// A status and its JSON body, already written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub status: u16,
    pub body: String,
}

/// Answers `PromQL` over the app's own metrics, in the Prometheus HTTP API shapes. Its calls
/// read files: the routes run them on the blocking pool.
pub trait MetricsBackend: Send + Sync {
    fn query(&self, query: &str, when: When) -> Answer;
    /// What this app's series give to `query`, as [`Part::to_json`] writes it.
    fn part(&self, query: &str, when: When) -> Answer;
    /// Keeps the points of an OTLP metrics request, in its JSON shape; `Err`: none was kept, and
    /// the exporter should send it again.
    fn ingest_otlp(&self, request: &Value) -> Result<Taken, String>;
}

/// What `/logs/search` was asked for. Times are unix ms, `end_ms` excluded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogSearch {
    pub text: String,
    pub levels: Vec<String>,
    pub app: Option<String>,
    pub trace_id: Option<String>,
    pub run_id: Option<String>,
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
    pub limit: usize,
}

/// What `/logs/count` was asked for: the lines of a search (its `limit` is the values of `by`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogCount {
    pub search: LogSearch,
    /// The field or label to group by.
    pub by: Option<String>,
    /// The field or label to add up instead of counting.
    pub sum: Option<String>,
    /// One point per step; `None`: one value for the whole time.
    pub step_ms: Option<i64>,
}

/// Reads the app's own logs; blocking, as [`MetricsBackend`].
pub trait LogsBackend: Send + Sync {
    /// The lines found, newest first.
    fn search(&self, search: &LogSearch) -> Answer;
    /// How many lines, or the sum of a number in them, in the shapes of [`MetricsBackend`].
    fn count(&self, count: &LogCount) -> Answer;
    /// Keeps the lines of an OTLP logs request, as [`MetricsBackend::ingest_otlp`].
    fn ingest_otlp(&self, request: &Value) -> Result<Taken, String>;
}

/// The backends of one server; one that is off is `None`.
#[derive(Clone, Default)]
pub struct Backends {
    pub metrics: Option<Arc<dyn MetricsBackend>>,
    /// The numbers of the runs, from the database: asked first, and for the runs alone.
    pub runs: Option<Arc<RunNumbers>>,
    pub logs: Option<Arc<dyn LogsBackend>>,
    /// The alerts BLOK evaluates and their silences.
    pub alerts: Option<Arc<dyn AlertStore>>,
}

impl std::fmt::Debug for Backends {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Backends")
            .field("metrics", &self.metrics.is_some())
            .field("runs", &self.runs.is_some())
            .field("logs", &self.logs.is_some())
            .field("alerts", &self.alerts.is_some())
            .finish()
    }
}

pub fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok/api/metrics/query", get(query))
        .route("/__blok/api/metrics/query_range", get(query_range))
        .route("/__blok/api/logs/search", get(search_logs))
        .route("/__blok/api/logs/count", get(count_logs))
        .route("/__blok/api/alerts", get(list_alerts))
        .route(
            "/__blok/api/alerts/silences",
            get(list_silences).post(create_silence),
        )
        .route("/__blok/api/alerts/silences/:id", delete(expire_silence))
}

impl IntoResponse for Answer {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let json = [(header::CONTENT_TYPE, "application/json")];
        (status, json, self.body).into_response()
    }
}

pub(crate) fn error(status: StatusCode, kind: &str, message: &str) -> Response {
    let body = json!({ "status": "error", "errorType": kind, "error": message });
    (status, Json(body)).into_response()
}

pub(crate) fn disabled(module: &str) -> Response {
    let message =
        format!("This server keeps no {module}: run `blokctl obs add {module} --backend blok`.");
    error(StatusCode::NOT_FOUND, "no_backend", &message)
}

/// Runs a backend's blocking call off the request threads.
async fn blocking(call: impl FnOnce() -> Answer + Send + 'static) -> Response {
    match tokio::task::spawn_blocking(call).await {
        Ok(answer) => answer.into_response(),
        Err(_) => failed(),
    }
}

fn failed() -> Response {
    let message = "The query failed.";
    error(StatusCode::INTERNAL_SERVER_ERROR, "internal", message)
}

type Params = BTreeMap<String, String>;

/// A parameter given in seconds (`1700000000.5`), in ms.
fn seconds(params: &Params, name: &str) -> Result<Option<i64>, String> {
    let Some(raw) = params.get(name).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    match raw.parse::<f64>() {
        // Past this a float no longer counts milliseconds.
        Ok(s) if s.is_finite() && s.abs() < 1e12 =>
        {
            #[allow(clippy::cast_possible_truncation)]
            Ok(Some((s * 1000.0).round() as i64))
        }
        _ => Err(format!("invalid parameter \"{name}\": expected seconds")),
    }
}

fn required(params: &Params, name: &str) -> Result<i64, String> {
    seconds(params, name)?.ok_or_else(|| format!("missing parameter \"{name}\""))
}

fn bad_data(message: &str) -> Response {
    error(StatusCode::BAD_REQUEST, "bad_data", message)
}

fn now_ms(state: &StudioState) -> i64 {
    i64::try_from(state.clock.now_ms()).unwrap_or(i64::MAX)
}

async fn query(State(state): State<StudioState>, Query(params): Query<Params>) -> Response {
    match seconds(&params, "time") {
        Ok(at) => {
            let at = at.unwrap_or_else(|| now_ms(&state));
            metrics(&state, &params, When::At(at)).await
        }
        Err(why) => bad_data(&why),
    }
}

async fn query_range(State(state): State<StudioState>, Query(params): Query<Params>) -> Response {
    let read = |name| required(&params, name);
    match (read("start"), read("end"), read("step")) {
        (Ok(start_ms), Ok(end_ms), Ok(step_ms)) => {
            let when = When::Range {
                start_ms,
                end_ms,
                step_ms,
            };
            metrics(&state, &params, when).await
        }
        (Err(why), ..) | (_, Err(why), _) | (.., Err(why)) => bad_data(&why),
    }
}

/// The app's other processes, when it has any and this Studio may ask them.
async fn elsewhere(
    state: &StudioState,
    keeps: fn(Keeps) -> bool,
) -> Option<(Arc<Fleet>, Vec<String>)> {
    let fleet = state.fleet.clone().filter(|f| keeps(f.keeps()))?;
    let others = fleet.others().await;
    (fleet.is_apart() || !others.is_empty()).then_some((fleet, others))
}

/// `query` over this process's series and those of every other, as one store would answer it.
async fn metrics(state: &StudioState, params: &Params, when: When) -> Response {
    let query = params.get("query").cloned().unwrap_or_default();
    if let Some(answer) = of_runs(state, &query, when).await {
        return answer;
    }
    let own = state.observability.metrics.clone();
    let Some((fleet, others)) = elsewhere(state, |keeps| keeps.metrics).await else {
        let Some(own) = own else {
            return disabled("metrics");
        };
        return blocking(move || own.query(&query, when)).await;
    };
    if let Err(err) = blok_promql::check(&query, when) {
        return refused(&err).into_response();
    }
    if own.is_none() && others.is_empty() {
        return away();
    }
    let (asked, uri) = (query.clone(), part_uri(&query, when));
    let mine = own.map(|own| tokio::task::spawn_blocking(move || own.part(&asked, when)));
    let mut heard = fleet.ask_each(others, &uri).await;
    hear_mine(&mut heard, mine).await;
    if heard.refused.is_some() || heard.said.is_empty() {
        return heard.nothing().unwrap_or_else(|| disabled("metrics"));
    }
    let said = std::mem::take(&mut heard.said);
    // Thousands of points: not on the request threads.
    let whole = tokio::task::spawn_blocking(move || {
        let parts = said.iter().map(|text| Part::from_json(text));
        let parts = parts.collect::<Result<_, _>>()?;
        Engine::default().whole(&query, when, parts)
    });
    match whole.await {
        Ok(Ok(result)) => heard.over(serde_json::from_str(&result.to_json()).unwrap_or_default()),
        Ok(Err(err)) => refused(&err).into_response(),
        Err(_) => failed(),
    }
}

/// The answer counted from the runs in the database, where they are read and are all it asks for.
async fn of_runs(state: &StudioState, query: &str, when: When) -> Option<Response> {
    let runs = state.observability.runs.as_ref()?;
    match runs.answer(query, when, now_ms(state)).await {
        Ok(counted) => counted.map(|counted| Json(counted.into_json()).into_response()),
        Err(NoCount::Query(err)) => Some(refused(&err).into_response()),
        Err(NoCount::Database(err)) => {
            eprintln!("[blok-studio] the runs were not counted: {}", err.code);
            let message = "The app's database did not answer.";
            Some(error(
                StatusCode::BAD_GATEWAY,
                "database_unavailable",
                message,
            ))
        }
    }
}

/// Counts in what this process keeps itself.
async fn hear_mine(heard: &mut Heard, mine: Option<tokio::task::JoinHandle<Answer>>) {
    let Some(mine) = mine else {
        return;
    };
    let answer = mine.await.ok().map(|answer| StudioAnswer {
        status: answer.status,
        content_type: String::new(),
        body: answer.body,
    });
    heard.take("this one".to_owned(), answer);
}

fn refused(err: &blok_promql::Error) -> Answer {
    Answer {
        status: err.http_status(),
        body: blok_promql::error_json(err),
    }
}

fn away() -> Response {
    let message = "No process of the app is running, and each keeps its own.";
    unavailable("app_away", message)
}

/// The path and query that ask `path` with `params`.
pub(super) fn uri(path: &str, params: &[(&str, String)]) -> String {
    let query = reqwest::Url::parse_with_params("http://app/", params);
    let query = query.ok().and_then(|url| url.query().map(str::to_owned));
    format!("/__blok/api/{path}?{}", query.unwrap_or_default())
}

fn part_uri(query: &str, when: When) -> String {
    let query = ("query", query.to_owned());
    match when {
        When::At(at) => uri("metrics/part", &[query, ("at", at.to_string())]),
        When::Range {
            start_ms,
            end_ms,
            step_ms,
        } => uri(
            "metrics/part",
            &[
                query,
                ("from", start_ms.to_string()),
                ("to", end_ms.to_string()),
                ("step", step_ms.to_string()),
            ],
        ),
    }
}

/// What one process of the app answers another's Studio about its own series; no port serves it.
pub(crate) fn of_itself() -> Router<StudioState> {
    Router::new().route("/__blok/api/metrics/part", get(part))
}

async fn part(State(state): State<StudioState>, Query(params): Query<Params>) -> Response {
    let Some(own) = state.observability.metrics.clone() else {
        return disabled("metrics");
    };
    let ms = |name: &str| params.get(name).and_then(|v| v.parse::<i64>().ok());
    let when = match (ms("at"), ms("from"), ms("to"), ms("step")) {
        (Some(at), ..) => When::At(at),
        (None, Some(start_ms), Some(end_ms), Some(step_ms)) => When::Range {
            start_ms,
            end_ms,
            step_ms,
        },
        _ => return bad_data("a part needs its time"),
    };
    if let Some(queries) = params.get("queries") {
        let Ok(queries) = serde_json::from_str::<Vec<String>>(queries) else {
            return bad_data("queries is not a list of texts");
        };
        return blocking(move || parts_of(own.as_ref(), &queries, when)).await;
    }
    let query = params.get("query").cloned().unwrap_or_default();
    blocking(move || own.part(&query, when)).await
}

fn log_search(params: &Params, (default, max): (usize, usize)) -> Result<LogSearch, String> {
    let text = |name: &str| params.get(name).filter(|v| !v.is_empty()).cloned();
    let limit = match text("limit") {
        None => default,
        Some(raw) => match raw.parse::<usize>() {
            Ok(n) if n > 0 => n.min(max),
            _ => return Err("invalid parameter \"limit\": expected a whole number".to_owned()),
        },
    };
    let levels = text("level").unwrap_or_default();
    Ok(LogSearch {
        text: text("q").unwrap_or_default(),
        levels: levels
            .split(',')
            .map(|l| l.trim().to_ascii_lowercase())
            .filter(|l| !l.is_empty())
            .collect(),
        app: text("app"),
        trace_id: text("trace_id").map(|t| t.to_ascii_lowercase()),
        run_id: text("run_id"),
        start_ms: seconds(params, "start")?,
        end_ms: seconds(params, "end")?,
        limit,
    })
}

async fn search_logs(
    State(state): State<StudioState>,
    kept: Option<Extension<PanelLines>>,
    Query(params): Query<Params>,
) -> Response {
    let search = match log_search(&params, (LOG_LIMIT, LOG_MAX)) {
        Ok(search) => search,
        Err(why) => return bad_data(&why),
    };
    if let Some(Extension(panel)) = kept {
        return panel.search(&search, now_ms(&state)).await;
    }
    let limit = search.limit;
    let asked: Vec<_> = params
        .iter()
        .map(|(k, v)| (k.as_str(), v.clone()))
        .collect();
    let uri = uri("logs/search", &asked);
    let mine = move |logs: Arc<dyn LogsBackend>| logs.search(&search);
    lines(&state, &uri, mine, |said| one_search(said, limit)).await
}

/// What `mine` answers from this process's lines, and `one` makes of every process's.
async fn lines(
    state: &StudioState,
    uri: &str,
    mine: impl FnOnce(Arc<dyn LogsBackend>) -> Answer + Send + 'static,
    one: impl FnOnce(&[String]) -> Value,
) -> Response {
    let own = state.observability.logs.clone();
    let Some((fleet, others)) = elsewhere(state, |keeps| keeps.logs).await else {
        let Some(own) = own else {
            return disabled("logging");
        };
        return blocking(move || mine(own)).await;
    };
    if own.is_none() && others.is_empty() {
        return away();
    }
    let mine = own.map(|own| tokio::task::spawn_blocking(move || mine(own)));
    let mut heard = fleet.ask_each(others, uri).await;
    hear_mine(&mut heard, mine).await;
    if heard.refused.is_none() && !heard.said.is_empty() {
        let said = std::mem::take(&mut heard.said);
        return heard.over(one(&said));
    }
    heard.nothing().unwrap_or_else(|| disabled("logging"))
}

fn log_count(params: &Params) -> Result<LogCount, String> {
    let text = |name: &str| params.get(name).filter(|v| !v.is_empty()).cloned();
    Ok(LogCount {
        search: log_search(params, (GROUPS, GROUPS_MAX))?,
        by: text("by"),
        sum: text("sum"),
        step_ms: seconds(params, "step")?,
    })
}

/// Whether the answer would say something of what the app wrote in its lines, and not only how many
/// there are: a field's values are somebody's e-mail as easily as a plan's name.
fn tells_values(count: &LogCount) -> bool {
    const OF_BLOK: [&str; 5] = ["level", "app", "replica", "source", "environment"];
    let by = count.by.as_deref();
    let by = by.is_some_and(|by| !OF_BLOK.contains(&by));
    by || count.sum.is_some() || !count.search.text.is_empty()
}

/// `GET /__blok/api/logs/count`: lines, or the sum of a number in them, by a field or label and
/// by time step, in the shapes of the metrics queries.
async fn count_logs(
    State(state): State<StudioState>,
    caller: Option<Extension<Caller>>,
    kept: Option<Extension<PanelLines>>,
    Query(params): Query<Params>,
) -> Response {
    let mut count = match log_count(&params) {
        Ok(count) => count,
        Err(why) => return bad_data(&why),
    };
    let hides = caller.is_some_and(|Extension(who)| !who.may(Permission::SeeValues));
    if hides && tells_values(&count) {
        let message = "Counting lines by what they say needs the permission seeValues.";
        return error(StatusCode::FORBIDDEN, "forbidden", message);
    }
    if let Some(Extension(panel)) = kept {
        return panel.count(&count, now_ms(&state)).await;
    }
    let (limit, by) = (count.search.limit, count.by.clone());
    if elsewhere(&state, |keeps| keeps.logs).await.is_none() {
        let mine = move |logs: Arc<dyn LogsBackend>| logs.count(&count);
        return lines(&state, "", mine, |_| Value::Null).await;
    }
    // The same time for every process, and the values one shows fewer of.
    let end = count.search.end_ms.unwrap_or_else(|| now_ms(&state));
    count.search.end_ms = Some(end);
    count.search.limit = GROUPS_MAX;
    let kept = params
        .iter()
        .filter(|(k, _)| !["end", "limit"].contains(&k.as_str()));
    let mut asked: Vec<_> = kept.map(|(k, v)| (k.as_str(), v.clone())).collect();
    asked.push(("end", format!("{}.{:03}", end / 1000, end % 1000)));
    asked.push(("limit", GROUPS_MAX.to_string()));
    let uri = uri("logs/count", &asked);
    let mine = move |logs: Arc<dyn LogsBackend>| logs.count(&count);
    lines(&state, &uri, mine, |said| {
        one_count(said, limit, by.as_deref())
    })
    .await
}

fn store_failed(err: &BlokError) -> Response {
    error(StatusCode::INTERNAL_SERVER_ERROR, &err.code, &err.message)
}

/// `GET /__blok/api/alerts`: pending, firing, silenced and just-resolved alerts, newest first.
async fn list_alerts(State(state): State<StudioState>) -> Response {
    let Some(store) = &state.observability.alerts else {
        return disabled("alerting");
    };
    let (alerts, silences) = match (store.load_alerts().await, store.list_silences().await) {
        (Ok(alerts), Ok(silences)) => (alerts, silences),
        (Err(err), _) | (_, Err(err)) => return store_failed(&err),
    };
    let now = now_ms(&state);
    let mut views = alert_views(&alerts, now, &silences);
    views.sort_by_key(|v| std::cmp::Reverse(v.alert.active_at));
    Json(json!({ "alerts": views, "now": now })).into_response()
}

fn silence_row(silence: &Silence, now: i64) -> Value {
    let mut row = json!(silence);
    row["state"] = json!(silence.state(now));
    row
}

async fn list_silences(State(state): State<StudioState>) -> Response {
    let Some(store) = &state.observability.alerts else {
        return disabled("alerting");
    };
    let now = now_ms(&state);
    match store.list_silences().await {
        Ok(all) => {
            let rows: Vec<Value> = all.iter().map(|s| silence_row(s, now)).collect();
            Json(json!({ "silences": rows })).into_response()
        }
        Err(err) => store_failed(&err),
    }
}

/// The body of `POST /__blok/api/alerts/silences`. Times in unix ms.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NewSilence {
    matchers: Vec<Matcher>,
    /// Now when absent.
    starts_at: Option<i64>,
    /// Two hours after it starts when absent.
    ends_at: Option<i64>,
    #[serde(default)]
    comment: String,
    /// Who asked, when no token says it (`blokctl dev`).
    created_by: Option<String>,
}

impl NewSilence {
    fn into_silence(self, subject: Option<String>, now: i64) -> Silence {
        let starts_at = self.starts_at.unwrap_or(now);
        let mut silence = Silence {
            id: String::new(),
            matchers: self.matchers,
            starts_at,
            ends_at: self
                .ends_at
                .unwrap_or_else(|| starts_at.saturating_add(SILENCE_MS)),
            created_by: subject
                .or(self.created_by)
                .unwrap_or_else(|| "studio".to_owned()),
            comment: self.comment,
            updated_at: now,
        };
        let hash = Sha256::digest(json!(silence).to_string());
        silence.id = hash.iter().take(8).fold(String::new(), |mut id, byte| {
            use std::fmt::Write as _;
            let _ = write!(id, "{byte:02x}");
            id
        });
        silence
    }
}

async fn create_silence(
    State(state): State<StudioState>,
    principal: Option<Extension<Principal>>,
    Json(body): Json<NewSilence>,
) -> Response {
    let Some(store) = &state.observability.alerts else {
        return disabled("alerting");
    };
    let now = now_ms(&state);
    let silence = body.into_silence(principal.map(|Extension(p)| p.subject), now);
    if let Err(why) = silence.validate() {
        return bad_data(&why);
    }
    match put_silence(store.as_ref(), &silence).await {
        Ok(()) => (StatusCode::CREATED, Json(silence_row(&silence, now))).into_response(),
        Err(err) => store_failed(&err),
    }
}

/// `DELETE /__blok/api/alerts/silences/:id` ends it now; it stays listed as expired a while.
async fn expire_silence(State(state): State<StudioState>, Path(id): Path<String>) -> Response {
    let Some(store) = &state.observability.alerts else {
        return disabled("alerting");
    };
    match store.expire_silence(&id, now_ms(&state)).await {
        Ok(true) => Json(json!({ "id": id, "expired": true })).into_response(),
        Ok(false) => error(StatusCode::NOT_FOUND, "not_found", "No such silence."),
        Err(err) => store_failed(&err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(pairs: &[(&str, &str)]) -> Params {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn times_are_seconds_with_a_fraction() {
        let p = params(&[("time", "1700000000.25"), ("bad", "soon"), ("empty", "")]);
        assert_eq!(seconds(&p, "time"), Ok(Some(1_700_000_000_250)));
        assert_eq!(seconds(&p, "empty"), Ok(None));
        assert!(seconds(&p, "bad").is_err());
        assert!(required(&p, "start").is_err());
    }

    #[test]
    fn a_log_search_reads_studio_parameters() {
        let p = params(&[
            ("q", "timeout"),
            ("level", "Error, warn"),
            ("start", "10"),
            ("limit", "999999"),
        ]);
        let search = log_search(&p, (LOG_LIMIT, LOG_MAX)).unwrap();
        assert_eq!(search.levels, ["error", "warn"]);
        assert_eq!(search.start_ms, Some(10_000));
        assert_eq!((search.end_ms, search.limit), (None, LOG_MAX));
        assert!(log_search(&params(&[("limit", "0")]), (1, 1)).is_err());
    }

    #[test]
    fn a_count_that_tells_what_lines_say_is_known() {
        let tells = |pairs: &[(&str, &str)]| tells_values(&log_count(&params(pairs)).unwrap());
        for safe in ["level", "app", "replica", "source", "environment"] {
            assert!(!tells(&[("by", safe), ("level", "error"), ("step", "60")]));
        }
        for asked in [
            ("by", "email"),
            ("by", "field.level"),
            ("sum", "cents"),
            ("q", "4242"),
        ] {
            assert!(tells(&[asked]), "{asked:?}");
        }
    }

    #[test]
    fn a_log_count_reads_its_group_sum_and_step() {
        let p = params(&[
            ("by", "level"),
            ("sum", "ms"),
            ("step", "3600"),
            ("q", "card"),
        ]);
        let count = log_count(&p).unwrap();
        assert_eq!(count.by.as_deref(), Some("level"));
        assert_eq!(count.sum.as_deref(), Some("ms"));
        assert_eq!(count.step_ms, Some(3_600_000));
        assert_eq!(
            (count.search.text.as_str(), count.search.limit),
            ("card", GROUPS)
        );
        assert_eq!(log_count(&Params::new()).unwrap().step_ms, None);
        assert!(log_count(&params(&[("step", "1h")])).is_err());
    }
}
