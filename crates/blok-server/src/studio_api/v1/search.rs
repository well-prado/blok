//! `GET /__blok/api/v1/search?q=`: one search over what the app has, for the box that opens with a
//! key (BLOK-440): its workflows, their blocks, its nodes, its runs, its connections, and what the
//! caller may do here.

use crate::studio_api::ask::Person;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use blok_domain::BlokError;
use blok_engine::RunSearch;
use blok_engine::studio_access::Permission;
use serde::Deserialize;
use serde_json::{Value, json};

use super::connection_state::uses;
use super::graph::starts;
use super::words::{best, score, words};
use super::{can, nodes};
use crate::studio_api::StudioState;
use crate::studio_api::access::Caller;

/// Hits of one kind when not told, and the most.
const LIMIT: usize = 8;
const MOST: usize = 50;
const KINDS: [&str; 6] = [
    "workflows",
    "blocks",
    "nodes",
    "runs",
    "connections",
    "actions",
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Ask {
    q: Option<String>,
    /// Kinds, comma-separated; all when absent.
    #[serde(rename = "in")]
    kinds: Option<String>,
    limit: Option<usize>,
}

pub(super) async fn find(
    State(state): State<StudioState>,
    caller: Option<Extension<Caller>>,
    Query(ask): Query<Ask>,
) -> (StatusCode, Json<Value>) {
    let kinds: Vec<&str> = match &ask.kinds {
        Some(kinds) => kinds.split(',').map(str::trim).collect(),
        None => KINDS.to_vec(),
    };
    if let Some(unknown) = kinds.iter().find(|kind| !KINDS.contains(kind)) {
        let message = format!("\"{unknown}\" is not one of {}.", KINDS.join(", "));
        let body = json!({ "error": "invalid_request", "message": message });
        return (StatusCode::BAD_REQUEST, Json(body));
    }
    let asked = words(ask.q.as_deref());
    let caller = caller.as_deref();
    let most = ask.limit.unwrap_or(LIMIT).clamp(1, MOST);
    let mut found = json!({});
    let mut failed = Vec::new();
    for kind in kinds {
        // Nothing typed yet: only what one can do.
        let hits = if asked.is_empty() && kind != "actions" {
            Ok((Vec::new(), 0))
        } else {
            match kind {
                "workflows" => Ok(workflows(&state, &asked, most)),
                "blocks" => Ok(blocks(&state, &asked, most)),
                "nodes" => Ok(nodes::found(&state, &asked, most)),
                "runs" => runs(&state, ask.q.as_deref().unwrap_or_default(), most).await,
                "connections" => connections(&state, &asked, most).await,
                _ => Ok(actions(&state, caller, &asked, most)),
            }
        };
        match hits {
            Ok((hits, total)) => found[kind] = json!({ "hits": hits, "total": total }),
            // The rest is still worth showing.
            Err(err) => failed.push(json!({ "in": kind, "error": err.code })),
        }
    }
    found["failed"] = json!(failed);
    (StatusCode::OK, Json(found))
}

type Hits = (Vec<Value>, usize);

fn workflows(state: &StudioState, asked: &[String], most: usize) -> Hits {
    let hits = state.workflows.iter().filter_map(|(id, workflow)| {
        let trigger = serde_json::to_value(&workflow.trigger).unwrap_or_default();
        let of = trigger.as_object().into_iter().flatten();
        let starts: Vec<Value> = of
            .filter(|(_, trigger)| !trigger.is_null())
            .map(|(kind, trigger)| json!({ "kind": kind, "of": starts(kind, trigger) }))
            .collect();
        let by: Vec<String> = starts.iter().map(|s| s["of"].to_string()).collect();
        let file = state.workflow_sources.get(id).map(|source| &source.file);
        let about = workflow.description.as_deref().unwrap_or_default();
        let score = score(asked, &[(3, id), (2, &by.join(" ")), (1, about)])?;
        Some((
            score,
            json!({
                "id": id, "name": workflow.name, "description": workflow.description,
                "triggers": starts, "file": file,
            }),
        ))
    });
    best(hits.collect(), most)
}

/// The steps by their name or their node, and the waits by theirs, wherever they are.
fn blocks(state: &StudioState, asked: &[String], most: usize) -> Hits {
    let mut hits = Vec::new();
    for (id, workflow) in state.workflows.iter() {
        let doc = serde_json::to_value(workflow).unwrap_or_default();
        named(&doc["steps"], "/steps", &mut |at, name, node| {
            let node_name = node.unwrap_or_default();
            if let Some(score) = score(asked, &[(3, name), (2, node_name)]) {
                let hit = json!({ "workflow": id, "at": at, "name": name, "node": node });
                hits.push((score, hit));
            }
        });
    }
    best(hits, most)
}

/// Calls `see` with the pointer, the name and the node of each named entry in `doc`.
fn named(doc: &Value, at: &str, see: &mut impl FnMut(&str, &str, Option<&str>)) {
    match doc {
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                named(item, &format!("{at}/{idx}"), see);
            }
        }
        Value::Object(entry) => {
            let wait = &entry.get("wait").unwrap_or(&Value::Null)["name"];
            let name = entry.get("name").and_then(Value::as_str);
            let node = entry.get("node").and_then(Value::as_str);
            if let Some(name) = name.filter(|_| node.is_some()).or(wait.as_str()) {
                see(at, name, node);
            }
            // Only where entries live: an input called `steps` is not a block.
            for inside in [
                "conditions",
                "parallel",
                "transaction",
                "steps",
                "onError",
                "undo",
            ] {
                if let Some(entries) = entry.get(inside) {
                    named(entries, &format!("{at}/{inside}"), see);
                }
            }
        }
        _ => {}
    }
}

/// A run by its id, its number or a tag; no words of what it did.
async fn runs(state: &StudioState, q: &str, most: usize) -> Result<Hits, BlokError> {
    let Some(store) = &state.trace_store else {
        return Ok((Vec::new(), 0));
    };
    let search = RunSearch {
        text: Some(q.trim().to_owned()),
        limit: u32::try_from(most).unwrap_or(u32::MAX),
        now_ms: state.clock.now_ms(),
        ..RunSearch::default()
    };
    let page = store.search_runs(&search).await?;
    let more = usize::from(page.next.is_some());
    let mut hits: Vec<Value> = page.runs.iter().map(|run| json!(run)).collect();
    for run in &mut hits {
        state.engine.redactor().redact(run);
    }
    let total = hits.len() + more;
    Ok((hits, total))
}

async fn connections(
    state: &StudioState,
    asked: &[String],
    most: usize,
) -> Result<Hits, BlokError> {
    let kept = match &state.connections {
        Some(panel) => super::connection_state::rows(state, panel.as_ref()).await?,
        None => uses(state)
            .into_iter()
            .map(|(name, of)| json!({ "name": name, "provider": of.providers.first() }))
            .collect(),
    };
    let hits = kept.iter().filter_map(|row| {
        let text = |key: &str| row[key].as_str().unwrap_or_default();
        let score = score(asked, &[(3, text("name")), (2, text("provider"))])?;
        let hit =
            json!({ "name": row["name"], "provider": row["provider"], "state": row["state"] });
        Some((score, hit))
    });
    Ok(best(hits.collect(), most))
}

/// What can be done from anywhere, when the caller may: the id Studio acts on, and words for it.
fn actions(state: &StudioState, caller: Option<&Caller>, asked: &[String], most: usize) -> Hits {
    // None of these asks a model, so whose account it would be does not matter.
    let can = can(state, caller, &Person::default());
    let opens = |permission| caller.is_none_or(|c| c.may(permission));
    let may = |what: &str| can[what] == true;
    let all = [
        (may("edit"), "workflow.new", "New workflow", "create add"),
        (
            may("edit"),
            "node.new",
            "New node",
            "create add write block code",
        ),
        (
            may("edit"),
            "check",
            "Check the project",
            "problems errors lint",
        ),
        (
            may("test"),
            "tests.run",
            "Run the tests",
            "cases properties faults",
        ),
        (
            opens(Permission::Edit) && state.connections.is_some(),
            "connection.new",
            "New connection",
            "connect add key secret account",
        ),
        (
            may("operate"),
            "runs.failed",
            "See the failed runs",
            "errors rerun again",
        ),
        (
            may("operate"),
            "runs.stuck",
            "See the stuck runs",
            "abandon undo",
        ),
        (
            opens(Permission::Operate) && state.metadata_store.is_some(),
            "workflow.pause",
            "Pause a workflow",
            "stop resume",
        ),
    ];
    let hits = all.into_iter().filter(|(may, ..)| *may);
    let hits = hits.filter_map(|(_, id, title, about)| {
        let score = score(asked, &[(3, title), (1, about)])?;
        Some((score, json!({ "id": id, "title": title })))
    });
    best(hits.collect(), most)
}
