//! `/__blok/api/v1/runs`: finding runs, comparing two, and acting on many (BLOK-423, BLOK-435).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use blok_domain::{BlokError, Principal};
use blok_engine::{
    BATCH_TAG, KeptWhy, MetadataRecord, RerunAsk, RunRow, RunSearch, RunState, TraceStore,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::graph;
use super::run;
use crate::studio_api::StudioState;
use crate::studio_api::run_filter::{
    Answer, Chosen, Listed, MOST_IDS, RunFilter, invalid, no_history, server_error, shown,
};
use crate::studio_api::runs::{idempotency_key, start_again};

type Pairs = Query<Vec<(String, String)>>;

/// Most rows of one page, and most runs one request runs again.
const PAGE_MAX: u32 = 100;
/// Rows an export reads at a time.
const EXPORT_PAGE: u32 = 500;
/// Runs one request deletes at most; it says when there are more.
const DELETE_MAX: usize = 5_000;
/// What was deleted, by whom and why, in the metadata store.
pub(in crate::studio_api) const DELETIONS: &str = "run-deletions";

/// `GET /runs`: a page of the runs the filters find, newest first; `include=path` adds the steps
/// each did.
pub(super) async fn list(State(state): State<StudioState>, Query(pairs): Pairs) -> Answer {
    let Some(store) = &state.trace_store else {
        return no_history();
    };
    let listed = Listed::read(pairs, PAGE_MAX).and_then(|listed| listed.strict(&["include"]));
    let listed = match listed {
        Ok(listed) => listed,
        Err(why) => return invalid(&why),
    };
    let paths = !listed.others.is_empty();
    if listed.others.iter().any(|(_, value)| value != "path") {
        return invalid("\"include\" takes only path.");
    }
    let search = match listed.search(state.clock.now_ms()) {
        Ok(search) => search,
        Err(why) => return invalid(&why),
    };
    match page(&state, store.as_ref(), &search, paths).await {
        Ok(answer) => shown(&state, answer),
        Err(err) => server_error(&err),
    }
}

pub(super) async fn page(
    state: &StudioState,
    store: &dyn TraceStore,
    search: &RunSearch,
    paths: bool,
) -> Result<Value, BlokError> {
    let found = store.search_runs(search).await?;
    let mut runs = json!(found.runs);
    if paths {
        let mut of = store.run_paths(&found.runs).await?;
        let mut waits: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for run in runs.as_array_mut().into_iter().flatten() {
            let steps = run["id"].as_str().and_then(|id| of.remove(id));
            let workflow = run["workflow"].as_str().unwrap_or_default().to_owned();
            let waits = waits.entry(workflow);
            let waits = waits.or_insert_with_key(|id| graph::waits(state, id));
            let steps = steps.unwrap_or_default();
            let steps = steps.iter().map(|step| {
                let kind = if waits.contains(&step.path) {
                    "wait"
                } else {
                    "step"
                };
                json!({ "path": step.path, "state": step.state, "kind": kind })
            });
            run["path"] = steps.collect();
        }
    }
    let next = found.next.map(|next| next.to_string());
    Ok(json!({ "runs": runs, "next": next }))
}

/// `GET /runs/count`: how many runs the filters find, by state.
pub(super) async fn count(State(state): State<StudioState>, Query(pairs): Pairs) -> Answer {
    let Some(store) = &state.trace_store else {
        return no_history();
    };
    let search = Listed::read(pairs, PAGE_MAX)
        .and_then(|listed| listed.strict(&[]))
        .and_then(|listed| listed.search(state.clock.now_ms()));
    let search = match search {
        Ok(search) => search,
        Err(why) => return invalid(&why),
    };
    match store.count_runs(&search).await {
        Ok(counts) => {
            let total: u64 = counts.values().sum();
            (
                StatusCode::OK,
                Json(json!({ "total": total, "byStatus": counts })),
            )
        }
        Err(err) => server_error(&err),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct Two {
    a: String,
    b: String,
}

/// `GET /runs/compare?a=&b=`: two runs step by step, and the first step where they part.
pub(super) async fn compare(State(state): State<StudioState>, two: Option<Query<Two>>) -> Answer {
    let Some(Query(two)) = two else {
        return invalid("Name the two runs: ?a=<id>&b=<id>.");
    };
    let mut both = Vec::new();
    for id in [&two.a, &two.b] {
        match run::read(&state, id).await {
            Ok(Some(answer)) => both.push(answer),
            Ok(None) => return run::none_kept(id),
            Err(err) => return server_error(&err),
        }
    }
    let [a, b] = &both[..] else {
        return invalid("Name the two runs: ?a=<id>&b=<id>.");
    };
    let steps = compared(a, b);
    let parts = steps.iter().find(|step| step["same"] == false);
    let same_text = !a["workflow"].is_null() && a["workflow"] == b["workflow"];
    let answer = json!({
        "a": a["run"],
        "b": b["run"],
        "sameWorkflow": a["run"]["workflow"] == b["run"]["workflow"],
        // Whether both ran the same version of it.
        "sameVersion": same_text,
        "sameInput": equal(&a["run"]["input"], &b["run"]["input"]),
        "partsAt": parts.map(|step| step["path"].clone()),
        "steps": steps,
    });
    (StatusCode::OK, Json(answer))
}

/// Whether two kept values are the same; `null` when one of them was not kept.
fn equal(a: &Value, b: &Value) -> Option<bool> {
    let kept = a["kept"] == true && b["kept"] == true;
    kept.then(|| a["value"] == b["value"])
}

/// The steps of both, in the order of the first, then the ones only the second has.
fn compared(a: &Value, b: &Value) -> Vec<Value> {
    let steps = |of: &Value| -> Vec<Value> { of["steps"].as_array().cloned().unwrap_or_default() };
    let (first, mut second) = (steps(a), steps(b));
    let mut both = Vec::new();
    for step in first {
        let at = second
            .iter()
            .position(|other| other["path"] == step["path"]);
        let other = at.map(|at| second.remove(at));
        both.push(side_by_side(Some(&step), other.as_ref()));
    }
    both.extend(second.iter().map(|step| side_by_side(None, Some(step))));
    both
}

fn side_by_side(a: Option<&Value>, b: Option<&Value>) -> Value {
    let brief = |step: Option<&Value>| {
        step.map(|step| {
            json!({ "state": step["state"], "durationMs": step["durationMs"],
                "attempts": step["attempts"], "error": step["error"] })
        })
    };
    let field = |name: &str| (a.map(|s| &s[name]), b.map(|s| &s[name]));
    let output = match (a, b) {
        (Some(a), Some(b)) => equal(&a["output"], &b["output"]),
        _ => None,
    };
    let (state_a, state_b) = field("state");
    let (error_a, error_b) = field("error");
    let same = state_a == state_b && error_a == error_b && output != Some(false);
    let known = a.or(b);
    json!({
        "path": known.map(|step| &step["path"]),
        "node": known.map(|step| &step["node"]),
        "a": brief(a),
        "b": brief(b),
        "sameOutput": output,
        "same": same,
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct RerunMany {
    #[serde(default)]
    runs: Vec<String>,
    filter: Option<RunFilter>,
}

/// `POST /runs/rerun`: runs many ended runs again, each once however often it is asked, unless
/// another `Idempotency-Key` says so. The answer's `batch` tells how they went.
pub(super) async fn rerun(
    State(state): State<StudioState>,
    principal: Option<Extension<Principal>>,
    headers: HeaderMap,
    body: Bytes,
) -> Answer {
    let Some(store) = &state.trace_store else {
        return no_history();
    };
    let asked = match serde_json::from_slice::<RerunMany>(&body) {
        Ok(asked) => Chosen {
            runs: asked.runs,
            filter: asked.filter,
        },
        Err(err) => return invalid(&err.to_string()),
    };
    if asked.runs.len() > PAGE_MAX as usize {
        return invalid(&format!("One request runs at most {PAGE_MAX} runs again."));
    }
    let mut search = match asked.search(state.clock.now_ms()) {
        Ok(search) => search,
        Err(why) => return invalid(&why),
    };
    search.limit = PAGE_MAX;
    if asked.filter.is_some() && search.states.is_empty() {
        return invalid("Say which \"status\" runs again, such as [\"failed\"].");
    }
    let found = match store.search_runs(&search).await {
        Ok(found) => found,
        Err(err) => return server_error(&err),
    };
    let key = idempotency_key(&headers);
    let ask = RerunAsk {
        batch: Some(batch_id(&state, key.as_deref())),
        key: key.or_else(|| Some("all failed".to_owned())),
        by: principal.map(|Extension(p)| p.subject),
        ..RerunAsk::default()
    };
    let missing = asked.runs.iter();
    let missing = missing.filter(|id| !found.runs.iter().any(|run| run.id == **id));
    let mut skipped: Vec<Value> = missing
        .map(|id| json!({ "runId": id, "error": "run_not_found", "message": "No such run is kept." }))
        .collect();
    let (mut started, mut before) = (Vec::new(), Vec::new());
    for run in &found.runs {
        match start_again(&state, &run.id, &ask).await {
            Ok(new) => {
                let to = if new.created {
                    &mut started
                } else {
                    &mut before
                };
                to.push(json!({ "runId": new.record.run_id, "retryOf": run.id }));
            }
            Err(err) => {
                let why = json!({ "runId": run.id, "error": err.code, "message": err.message });
                skipped.push(why);
            }
        }
    }
    let answer = json!({
        "batch": ask.batch,
        "started": started,
        // Run again by an earlier request with the same key.
        "alreadyStarted": before,
        "skipped": skipped,
        "more": found.next.is_some(),
    });
    (StatusCode::ACCEPTED, Json(answer))
}

/// The same `Idempotency-Key` is the same batch, so a request sent twice follows the runs the
/// first one started.
fn batch_id(state: &StudioState, key: Option<&str>) -> String {
    let own = || blok_engine::fresh_id(state.clock.now_ms());
    let text = key.map_or_else(own, str::to_owned);
    let digest = Sha256::digest(text.as_bytes());
    let mut id = "batch_".to_owned();
    for byte in digest.iter().take(10) {
        let _ = write!(id, "{byte:02x}");
    }
    id
}

/// `GET /runs/rerun/:batch`: how the runs of a batch went.
pub(super) async fn batch(State(state): State<StudioState>, Path(id): Path<String>) -> Answer {
    let Some(store) = &state.trace_store else {
        return no_history();
    };
    let search = RunSearch {
        tags: [(BATCH_TAG.to_owned(), id.clone())].into(),
        limit: PAGE_MAX,
        now_ms: state.clock.now_ms(),
        ..RunSearch::default()
    };
    let found = match store.search_runs(&search).await {
        Ok(found) if !found.runs.is_empty() => found,
        Ok(_) => {
            let message = format!("No run of a batch \"{id}\" is kept.");
            let body = json!({ "error": "batch_not_found", "message": message });
            return (StatusCode::NOT_FOUND, Json(body));
        }
        Err(err) => return server_error(&err),
    };
    let many = |is: fn(RunState) -> bool| found.runs.iter().filter(|r| is(r.status)).count();
    let answer = json!({
        "batch": id,
        "total": found.runs.len(),
        "passed": many(|state| state == RunState::Completed),
        "failed": many(RunState::is_failure),
        "cancelled": many(|state| state == RunState::Cancelled),
        "open": many(|state| !state.has_ended() && state != RunState::Stuck),
        "runs": found.runs,
    });
    shown(&state, answer)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Csv,
    Ndjson,
}

/// `GET /runs/export?format=csv|ndjson` with the filters of the list: every run found, written
/// while it is read. What the runs were given and returned is not in it.
pub(super) async fn export(State(state): State<StudioState>, Query(pairs): Pairs) -> Response {
    let Some(store) = state.trace_store.clone() else {
        return no_history().into_response();
    };
    let listed = match Listed::read(pairs, EXPORT_PAGE).and_then(|l| l.strict(&["format"])) {
        Ok(listed) => listed,
        Err(why) => return invalid(&why).into_response(),
    };
    let format = match listed.others.last().map(|(_, value)| value.as_str()) {
        None | Some("csv") => Format::Csv,
        Some("ndjson") => Format::Ndjson,
        Some(_) => return invalid("\"format\" is csv or ndjson.").into_response(),
    };
    let mut search = match listed.search(state.clock.now_ms()) {
        Ok(search) => search,
        Err(why) => return invalid(&why).into_response(),
    };
    search.limit = EXPORT_PAGE;
    // The first page before the answer starts, so a failure is still an error of the request.
    let first = match store.search_runs(&search).await {
        Ok(page) => page,
        Err(err) => return server_error(&err).into_response(),
    };
    let head = (format == Format::Csv).then(|| CSV_HEAD.to_owned());
    let pages = futures::stream::try_unfold(Some((first, head)), move |page| {
        let (store, engine, mut search) = (
            Arc::clone(&store),
            Arc::clone(&state.engine),
            search.clone(),
        );
        async move {
            let Some((page, head)) = page else {
                return Ok::<_, BlokError>(None);
            };
            let mut text = head.unwrap_or_default();
            for run in &page.runs {
                let mut row = json!(run);
                engine.redactor().redact(&mut row);
                match format {
                    Format::Csv => text += &csv_line(&row),
                    Format::Ndjson => {
                        let _ = writeln!(text, "{row}");
                    }
                }
            }
            let Some(next) = page.next else {
                return Ok(Some((Bytes::from(text), None)));
            };
            search.after = Some(next);
            let page = store.search_runs(&search).await?;
            Ok(Some((Bytes::from(text), Some((page, None)))))
        }
    });
    let (kind, name) = match format {
        Format::Csv => ("text/csv; charset=utf-8", "runs.csv"),
        Format::Ndjson => ("application/x-ndjson", "runs.ndjson"),
    };
    let as_file = format!("attachment; filename=\"{name}\"");
    let headers = [
        (header::CONTENT_TYPE, kind.to_owned()),
        (header::CONTENT_DISPOSITION, as_file),
    ];
    (headers, Body::from_stream(pages)).into_response()
}

const CSV_COLUMNS: [&str; 14] = [
    "number",
    "id",
    "workflow",
    "status",
    "startedAtMs",
    "endedAtMs",
    "durationMs",
    "errorCode",
    "error",
    "startedBy",
    "subject",
    "key",
    "parentRunId",
    "tags",
];
const CSV_HEAD: &str = "number,id,workflow,status,startedAtMs,endedAtMs,durationMs,errorCode,error,startedBy,subject,key,parentRunId,tags\r\n";

fn csv_line(row: &Value) -> String {
    let cells = CSV_COLUMNS.map(|column| match &row[column] {
        Value::Null => String::new(),
        Value::String(text) => csv_text(text),
        Value::Object(tags) => {
            let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
            let all = tags
                .iter()
                .map(|(name, value)| format!("{name}={}", text(value)));
            csv_text(&all.collect::<Vec<_>>().join("; "))
        }
        other => other.to_string(),
    });
    cells.join(",") + "\r\n"
}

/// A text as a cell. One a spreadsheet would run as a formula gets a `'` before it: tags and
/// errors come from whoever called the app.
fn csv_text(text: &str) -> String {
    let formula = text.starts_with(['=', '+', '-', '@', '\t', '\r']);
    let text = if formula {
        format!("'{text}")
    } else {
        text.to_owned()
    };
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct DeleteMany {
    #[serde(default)]
    runs: Vec<String>,
    filter: Option<RunFilter>,
    #[serde(default)]
    reason: String,
    /// Only says how many it would delete and how many stay.
    #[serde(default)]
    dry_run: bool,
}

/// `POST /runs/delete`: deletes ended runs for good, with all that was kept of them, and records
/// who did it and why. Open runs stay, and so do the ones something may still ask for.
pub(super) async fn delete(
    State(state): State<StudioState>,
    principal: Option<Extension<Principal>>,
    body: Bytes,
) -> Answer {
    let (Some(store), Some(notes)) = (&state.trace_store, &state.metadata_store) else {
        return no_history();
    };
    let asked = match serde_json::from_slice::<DeleteMany>(&body) {
        Ok(asked) => asked,
        Err(err) => return invalid(&err.to_string()),
    };
    let (dry_run, reason) = (asked.dry_run, asked.reason.trim().to_owned());
    let chosen = Chosen {
        runs: asked.runs,
        filter: asked.filter,
    };
    let now = state.clock.now_ms();
    let search = match chosen.search(now) {
        Ok(search) => search,
        Err(why) => return invalid(&why),
    };
    if dry_run {
        return match store.count_runs(&search).await {
            Ok(counts) => {
                let of = |ended: bool| -> u64 {
                    let of = counts
                        .iter()
                        .filter(|(state, _)| state.has_ended() == ended);
                    of.map(|(_, runs)| runs).sum()
                };
                let answer = json!({ "wouldDelete": of(true), "open": of(false) });
                (StatusCode::OK, Json(answer))
            }
            Err(err) => server_error(&err),
        };
    }
    if reason.is_empty() {
        return invalid("Send \"reason\": why the runs are deleted. It is recorded.");
    }
    let which = json!({ "runs": chosen.runs, "filter": serde_json::from_slice::<Value>(&body)
        .map_or(Value::Null, |body| body["filter"].clone()) });
    let mut note = MetadataRecord {
        namespace: DELETIONS.to_owned(),
        key: format!("{now:015}-{}", batch_id(&state, None)),
        value: json!({ "by": principal.map(|Extension(p)| p.subject), "reason": reason,
            "atMs": now, "asked": which, "deleted": 0, "done": false }),
        updated_at_ms: now,
    };
    // Written before the first run goes, so a process that dies here leaves who asked.
    if let Err(err) = notes.put(&note).await {
        return server_error(&err);
    }
    let gone = delete_found(store.as_ref(), search, now).await;
    note.value["deleted"] = json!(gone.deleted);
    note.value["done"] = json!(gone.error.is_none());
    let updated = notes.put(&note).await;
    if let Some(err) = gone.error.or(updated.err()) {
        return server_error(&err);
    }
    let answer = json!({ "deleted": gone.deleted, "kept": gone.kept, "keptRuns": gone.some,
        "more": gone.more });
    (StatusCode::OK, Json(answer))
}

#[derive(Default)]
struct Gone {
    deleted: usize,
    /// How many stayed, by why, and the first of them.
    kept: Map<String, Value>,
    some: Vec<Value>,
    more: bool,
    error: Option<BlokError>,
}

impl Gone {
    fn keep(&mut self, id: &str, why: KeptWhy) {
        let why = json!(why).as_str().unwrap_or_default().to_owned();
        let count = self.kept.get(&why).and_then(Value::as_u64).unwrap_or(0);
        self.kept.insert(why.clone(), json!(count + 1));
        if self.some.len() < PAGE_MAX as usize {
            self.some.push(json!({ "runId": id, "why": why }));
        }
    }
}

/// Page after page, past the ones that stay.
async fn delete_found(store: &dyn TraceStore, mut search: RunSearch, now_ms: u64) -> Gone {
    let mut gone = Gone::default();
    search.limit = u32::try_from(MOST_IDS).unwrap_or(PAGE_MAX);
    if search.states.is_empty() && search.run_ids.is_empty() {
        let ended = RunState::ALL.into_iter().filter(|state| state.has_ended());
        search.states = ended.collect();
    }
    let mut missing = search.run_ids.clone();
    loop {
        let page = match store.search_runs(&search).await {
            Ok(page) => page,
            Err(err) => {
                gone.error = Some(err);
                return gone;
            }
        };
        let ids: Vec<String> = page.runs.into_iter().map(|run: RunRow| run.id).collect();
        missing.retain(|id| !ids.contains(id));
        match store.delete_runs(&ids, now_ms).await {
            Ok(done) => {
                gone.deleted += done.deleted.len();
                for (id, why) in &done.kept {
                    gone.keep(id, *why);
                }
            }
            Err(err) => {
                gone.error = Some(err);
                return gone;
            }
        }
        search.after = page.next;
        if search.after.is_none() || gone.deleted >= DELETE_MAX {
            break;
        }
    }
    gone.more = search.after.is_some();
    for id in &missing {
        gone.keep(id, KeptWhy::NotFound);
    }
    gone
}

/// `GET /runs/deletions`: what was deleted, newest first.
pub(super) async fn deletions(State(state): State<StudioState>) -> Answer {
    let Some(notes) = &state.metadata_store else {
        return no_history();
    };
    match notes.list(DELETIONS).await {
        Ok(notes) => {
            let all = notes
                .into_iter()
                .rev()
                .take(MOST_IDS)
                .map(|note| note.value);
            shown(&state, json!({ "deletions": all.collect::<Vec<_>>() }))
        }
        Err(err) => server_error(&err),
    }
}

#[cfg(test)]
mod tests {
    use super::{CSV_COLUMNS, CSV_HEAD, csv_text};

    #[test]
    fn a_cell_is_quoted_and_never_a_formula() {
        assert_eq!(csv_text("plain"), "plain");
        assert_eq!(csv_text("a, \"b\"\nc"), "\"a, \"\"b\"\"\nc\"");
        assert_eq!(csv_text("=HYPERLINK(1)"), "'=HYPERLINK(1)");
        assert_eq!(csv_text("@sum(a,b)"), "\"'@sum(a,b)\"");
        assert_eq!(CSV_HEAD, CSV_COLUMNS.join(",") + "\r\n");
    }
}
