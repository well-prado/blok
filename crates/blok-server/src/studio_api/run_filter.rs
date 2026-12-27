//! Which runs a request asks for (BLOK-423): read of a query string or of a JSON body, into the
//! same search. A filter BLOK does not know is refused, never left out: `?statu=failed` would list
//! every run as if all had failed.

use std::collections::BTreeMap;

use axum::Json;
use axum::http::StatusCode;
use blok_engine::{RunCursor, RunSearch, RunState};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::studio_api::StudioState;

pub(super) type Answer = (StatusCode, Json<Value>);

/// Most ids one request names.
pub(super) const MOST_IDS: usize = 500;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct RunFilter {
    pub workflow: Option<String>,
    pub status: Vec<String>,
    /// Started at or after, and before, in ms since 1970.
    pub since_ms: Option<u64>,
    pub until_ms: Option<u64>,
    /// Took at least this long.
    pub min_ms: Option<u64>,
    /// `!cron`: by anything but a schedule.
    pub started_by: Option<String>,
    pub subject: Option<String>,
    pub parent_run_id: Option<String>,
    pub retry_of: Option<String>,
    pub error_code: Option<String>,
    pub tags: BTreeMap<String, String>,
    /// A number (`#4821`), a run id or the value of any tag.
    pub q: Option<String>,
}

const TAKES: &str = "workflow, status, sinceMs, untilMs, minMs, startedBy, subject, parentRunId, retryOf, errorCode, tag=<name>:<value> and q";

/// How a run starts, as `startedBy` names it.
const STARTERS: [&str; 11] = [
    "http", "cron", "queue", "stream", "channel", "mcp", "run", "runs", "release", "rerun", "cli",
];

/// The filter and the page a list was asked for.
#[derive(Debug, Default)]
pub(super) struct Listed {
    pub filter: RunFilter,
    pub after: Option<RunCursor>,
    pub limit: u32,
    /// The names that are no filter, for a caller that takes more or leaves them out.
    pub others: Vec<(String, String)>,
}

impl Listed {
    /// The names a list takes, `most` rows a page; the rest are in `others`.
    pub fn read(pairs: Vec<(String, String)>, most: u32) -> Result<Self, String> {
        let mut listed = Self {
            limit: most.min(50),
            ..Self::default()
        };
        for (name, value) in pairs {
            match name.as_str() {
                "limit" => {
                    let limit = u32::try_from(whole("limit", &value)?).unwrap_or(most);
                    listed.limit = limit.clamp(1, most);
                }
                "after" => {
                    let after = RunCursor::parse(&value);
                    let after = after.ok_or("\"after\" is the \"next\" of the page before.")?;
                    listed.after = Some(after);
                }
                _ => {
                    if !listed.filter.take(&name, &value)? {
                        listed.others.push((name, value));
                    }
                }
            }
        }
        Ok(listed)
    }

    /// The names in `others` refused, but the ones `also` says.
    pub fn strict(self, also: &[&str]) -> Result<Self, String> {
        let unknown = self.others.iter().map(|(name, _)| name);
        match unknown.clone().find(|name| !also.contains(&name.as_str())) {
            None => Ok(self),
            Some(name) => {
                let more: Vec<&str> = [&["limit", "after"], also].concat();
                let more = more.join(", ");
                Err(format!(
                    "There is no filter \"{name}\". A list of runs takes {TAKES}, and {more}."
                ))
            }
        }
    }

    pub fn search(self, now_ms: u64) -> Result<RunSearch, String> {
        Ok(RunSearch {
            after: self.after,
            limit: self.limit,
            ..self.filter.search(now_ms)?
        })
    }
}

fn whole(name: &str, value: &str) -> Result<u64, String> {
    let read = value.parse();
    read.map_err(|_| format!("\"{name}\" is a whole number, not \"{value}\"."))
}

impl RunFilter {
    /// Takes a pair of the query string; `false` when it is no filter.
    fn take(&mut self, name: &str, value: &str) -> Result<bool, String> {
        let text = || Some(value.to_owned());
        match name {
            "workflow" => self.workflow = text(),
            "status" => self.status.extend(value.split(',').map(str::to_owned)),
            "sinceMs" => self.since_ms = Some(whole(name, value)?),
            "untilMs" => self.until_ms = Some(whole(name, value)?),
            "minMs" => self.min_ms = Some(whole(name, value)?),
            "startedBy" => self.started_by = text(),
            "subject" => self.subject = text(),
            "parentRunId" => self.parent_run_id = text(),
            "retryOf" => self.retry_of = text(),
            "errorCode" => self.error_code = text(),
            "q" => self.q = text().filter(|text| !text.trim().is_empty()),
            "tag" => {
                let pair = value.split_once(':').filter(|(name, _)| !name.is_empty());
                let (tag, value) = pair.ok_or("Write a tag as tag=order:1042.")?;
                self.tags.insert(tag.to_owned(), value.to_owned());
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// Whether it leaves no run out.
    pub fn is_empty(&self) -> bool {
        let Self {
            workflow,
            status,
            since_ms,
            until_ms,
            min_ms,
            started_by,
            subject,
            parent_run_id,
            retry_of,
            error_code,
            tags,
            q,
        } = self;
        let texts = [
            workflow,
            started_by,
            subject,
            parent_run_id,
            retry_of,
            error_code,
            q,
        ];
        texts.iter().all(|text| text.is_none())
            && [since_ms, until_ms, min_ms].iter().all(|ms| ms.is_none())
            && status.is_empty()
            && tags.is_empty()
    }

    /// The search, without a page; an unknown state is refused.
    pub fn search(self, now_ms: u64) -> Result<RunSearch, String> {
        let states = self.status.iter().map(|raw| {
            RunState::parse(raw).ok_or_else(|| {
                let all: Vec<&str> = RunState::ALL.iter().map(|state| state.as_str()).collect();
                format!("No run is \"{raw}\": status is one of {}.", all.join(", "))
            })
        });
        let states = states.collect::<Result<Vec<_>, _>>()?;
        let by = self.started_by.as_deref();
        let not_by = by.and_then(|by| by.strip_prefix('!'));
        if let Some(by) = not_by.or(by)
            && !STARTERS.contains(&by)
        {
            let all = STARTERS.join(", ");
            return Err(format!(
                "Nothing starts a run by \"{by}\": startedBy is one of {all}, or one with ! before it for all the others."
            ));
        }
        Ok(RunSearch {
            workflow_id: self.workflow,
            states,
            since_ms: self.since_ms,
            until_ms: self.until_ms,
            min_ms: self.min_ms,
            not_started_by: not_by.map(str::to_owned),
            started_by: self.started_by.filter(|by| !by.starts_with('!')),
            subject: self.subject,
            parent_run_id: self.parent_run_id,
            retry_of: self.retry_of,
            error_code: self.error_code,
            tags: self.tags,
            text: self.q.map(|text| text.trim().to_owned()),
            now_ms,
            ..RunSearch::default()
        })
    }
}

/// The runs a request that acts on many names: a list of ids, or a filter.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Chosen {
    pub runs: Vec<String>,
    pub filter: Option<RunFilter>,
}

impl Chosen {
    /// Refuses a request that names nothing: an empty filter would take every run.
    pub fn search(&self, now_ms: u64) -> Result<RunSearch, String> {
        let which = "Name the runs: \"runs\": [\"<id>\", ..], or \"filter\": { \"status\": [\"failed\"], .. }, one of the two.";
        match (&self.filter, self.runs.len()) {
            (None, 1..=MOST_IDS) => Ok(RunSearch {
                run_ids: self.runs.clone(),
                now_ms,
                ..RunSearch::default()
            }),
            (None, count) if count > MOST_IDS => Err(format!(
                "\"runs\" takes at most {MOST_IDS} ids; use a \"filter\" for more."
            )),
            (Some(filter), 0) if !filter.is_empty() => filter.clone().search(now_ms),
            _ => Err(which.to_owned()),
        }
    }
}

pub(super) fn invalid(message: &str) -> Answer {
    let reply = json!({ "error": "invalid_request", "message": message });
    (StatusCode::BAD_REQUEST, Json(reply))
}

pub(super) fn server_error(err: &blok_domain::BlokError) -> Answer {
    let reply = json!({ "error": err.code, "message": err.message });
    (StatusCode::INTERNAL_SERVER_ERROR, Json(reply))
}

pub(super) fn no_history() -> Answer {
    let message = "This app keeps no history of its runs.";
    let reply = json!({ "error": "trace_store_not_configured", "message": message });
    (StatusCode::NOT_IMPLEMENTED, Json(reply))
}

/// Every answer built from stored runs goes out through the engine's redactor: the journal keeps
/// secrets for replay, people and tools see them hidden (ADR 0030).
pub(super) fn shown(state: &StudioState, mut answer: Value) -> Answer {
    state.engine.redactor().redact(&mut answer);
    (StatusCode::OK, Json(answer))
}
