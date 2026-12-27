//! The app's log lines, which the panel keeps and the app does not (BLOK-558). It gives them to a
//! person by the pass that came with their ticket, so each request here is somebody's, and asking
//! wakes no app.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use blok_domain::parse_rfc3339_ms;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use super::panel::{NoLines, Panel};
use super::sessions::OpensProjects;
use crate::studio_api::observability::{LogCount, LogSearch, disabled, error};

/// The most lines the panel gives at once.
const LINES_MAX: usize = 1_000;
/// How far back a search looks when not told.
const BACK_MS: i64 = 24 * 60 * 60 * 1_000;

/// A line as the panel has it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PanelLine {
    /// When it was written, RFC 3339.
    pub at: String,
    /// `stdout` or `stderr`.
    #[serde(default)]
    pub stream: String,
    /// As the app wrote it.
    pub text: String,
    /// Which of the app's processes wrote it.
    #[serde(default)]
    pub replica: String,
}

/// The lines of one project, for one person.
#[derive(Clone)]
pub(crate) struct PanelLines {
    pub panel: Arc<Panel>,
    pub opener: Arc<dyn OpensProjects>,
    pub project: String,
    pub pass: Arc<str>,
}

#[derive(Deserialize)]
struct Found {
    kept: bool,
    #[serde(default)]
    lines: Vec<PanelLine>,
    /// Older ones are there too.
    #[serde(default)]
    more: bool,
}

#[derive(Deserialize)]
struct Counted {
    kept: bool,
    #[serde(default)]
    counts: Vec<Lines>,
}

#[derive(Deserialize)]
struct Lines {
    /// The end of the step.
    at: String,
    #[serde(default)]
    level: Option<String>,
    #[serde(rename = "lines")]
    count: u64,
}

impl PanelLines {
    fn ask(&self, search: &LogSearch, (from, to): (i64, i64)) -> Value {
        let mut ask = json!({
            "project_id": self.project, "pass": &*self.pass,
            "from": moment(from), "to": moment(to),
        });
        // A line holds the trace it is of, and the panel looks for text.
        let text = Some(&search.text).filter(|text| !text.is_empty());
        if let Some(text) = text.or(search.trace_id.as_ref()) {
            ask["q"] = json!(text);
        }
        if let Some(run) = &search.run_id {
            ask["run_id"] = json!(run);
        }
        if !search.levels.is_empty() {
            ask["levels"] = json!(search.levels);
        }
        ask
    }

    pub(crate) async fn search(&self, search: &LogSearch, now_ms: i64) -> Response {
        let mut ask = self.ask(search, times(search, now_ms));
        ask["limit"] = json!(search.limit.min(LINES_MAX));
        let found: Found = match self.panel.logs("logs", &ask).await {
            Ok(found) => found,
            Err(why) => return no_lines(why),
        };
        if !found.kept {
            return disabled("logging");
        }
        let mut lines: Vec<Value> = found.lines.iter().map(|l| self.opener.line(l)).collect();
        if let Some(app) = &search.app {
            lines.retain(|line| line["app"] == **app);
        }
        Json(json!({ "lines": lines, "more": found.more })).into_response()
    }

    /// In the shapes of the metrics queries, as the app's own store counts.
    pub(crate) async fn count(&self, count: &LogCount, now_ms: i64) -> Response {
        let by_level = match count.by.as_deref() {
            None => false,
            Some("level") => true,
            Some(_) => return not_counted(),
        };
        if count.sum.is_some() || count.search.app.is_some() {
            return not_counted();
        }
        let times = times(&count.search, now_ms);
        let mut ask = self.ask(&count.search, times);
        if by_level {
            ask["by"] = json!("level");
        }
        if let Some(step) = count.step_ms {
            ask["step_seconds"] = json!((step / 1_000).max(1));
        }
        match self.panel.logs::<Counted>("logs/count", &ask).await {
            Ok(counted) if counted.kept => {
                Json(series(counted.counts, count, times.1)).into_response()
            }
            Ok(_) => disabled("logging"),
            Err(why) => no_lines(why),
        }
    }
}

fn moment(ms: i64) -> String {
    let at = DateTime::<Utc>::from_timestamp_millis(ms).unwrap_or_default();
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn times(search: &LogSearch, now_ms: i64) -> (i64, i64) {
    let to = search.end_ms.unwrap_or(now_ms);
    (search.start_ms.unwrap_or(to - BACK_MS), to)
}

/// Unix seconds, whole when they are.
fn seconds(ms: i64) -> Value {
    if ms % 1_000 == 0 {
        return json!(ms / 1_000);
    }
    // A date's milliseconds are far below 2^53.
    #[allow(clippy::cast_precision_loss)]
    let seconds = ms as f64 / 1_000.0;
    json!(seconds)
}

fn series(counts: Vec<Lines>, count: &LogCount, end_ms: i64) -> Value {
    let mut groups: BTreeMap<String, BTreeMap<i64, u64>> = BTreeMap::new();
    for one in counts {
        let at = parse_rfc3339_ms(&one.at).ok();
        let at = at.and_then(|at| i64::try_from(at).ok()).unwrap_or(end_ms);
        let of = groups.entry(one.level.unwrap_or_default()).or_default();
        *of.entry(at).or_default() += one.count;
    }
    let result: Vec<Value> = groups
        .into_iter()
        .map(|(level, points)| {
            let metric = if count.by.is_some() {
                json!({ "level": level })
            } else {
                json!({})
            };
            if count.step_ms.is_none() {
                let all: u64 = points.values().sum();
                return json!({ "metric": metric, "value": [seconds(end_ms), all.to_string()] });
            }
            let points = points.iter();
            let values: Vec<Value> = points
                .map(|(at, lines)| json!([seconds(*at), lines.to_string()]))
                .collect();
            json!({ "metric": metric, "values": values })
        })
        .collect();
    let kind = if count.step_ms.is_some() {
        "matrix"
    } else {
        "vector"
    };
    json!({ "status": "success", "data": { "resultType": kind, "result": result } })
}

fn not_counted() -> Response {
    let message = "Here lines are counted by level only.";
    error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "unsupported_query",
        message,
    )
}

fn no_lines(why: NoLines) -> Response {
    let said = match why {
        NoLines::Pass => "it no longer takes this person's pass",
        NoLines::Store => "what keeps them did not answer",
        NoLines::Panel => "it did not answer as expected",
    };
    eprintln!("[blok-studio] the panel gave no log lines: {said}");
    let message = "The panel did not give the log lines. Try again in a moment.";
    error(StatusCode::BAD_GATEWAY, "logs_unavailable", message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(at: &str, level: Option<&str>, count: u64) -> Lines {
        let (at, level) = (at.to_owned(), level.map(str::to_owned));
        Lines { at, level, count }
    }

    #[test]
    fn counts_have_the_shapes_of_a_metric() {
        let found = || {
            vec![
                lines("2026-12-27T12:00:00Z", Some("error"), 2),
                lines("2026-12-27T12:01:00Z", Some("error"), 1),
                lines("2026-12-27T12:01:00Z", None, 4),
            ]
        };
        let mut count = LogCount {
            by: Some("level".to_owned()),
            step_ms: Some(60_000),
            ..LogCount::default()
        };
        let body = series(found(), &count, 0);
        assert_eq!(body["data"]["resultType"], "matrix");
        let want = json!([
            { "metric": { "level": "" }, "values": [[1_798_372_860, "4"]] },
            { "metric": { "level": "error" }, "values": [[1_798_372_800, "2"], [1_798_372_860, "1"]] },
        ]);
        assert_eq!(body["data"]["result"], want);
        count.step_ms = None;
        let body = series(found(), &count, 1_798_373_400_500);
        assert_eq!(body["data"]["resultType"], "vector");
        assert_eq!(
            body["data"]["result"][1]["value"],
            json!([1_798_373_400.5, "3"])
        );
    }
}
