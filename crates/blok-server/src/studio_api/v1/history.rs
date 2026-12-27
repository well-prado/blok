//! `/__blok/api/v1/history`: the versions of one workflow, what changed between two of them, and
//! an old one back as a draft; `/__blok/api/v1/releases`: the whole project at each release
//! (BLOK-449).

use std::collections::BTreeMap;

use axum::extract::{Path, Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use blok_domain::diff::{field_changes, workflow_changes};
use blok_domain::{BlokError, ErrorCategory};
use blok_engine::releases::{Kept, PartKind, Releases};
use serde::Deserialize;
use serde_json::{Value, json};

use super::files::{Headers, Refused, Reply, files_as, may_act};
use crate::studio_api::StudioState;
use crate::studio_api::files::Written;
use crate::studio_api::history::{History, NOW, Which};

const LIMIT: usize = 50;
const MAX_LIMIT: usize = 200;

pub(super) fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok/api/v1/history", get(versions))
        .route("/__blok/api/v1/history/version", get(version))
        .route("/__blok/api/v1/history/compare", get(compare))
        .route("/__blok/api/v1/history/restore", post(restore))
        .route("/__blok/api/v1/releases", get(releases))
        .route("/__blok/api/v1/releases/compare", get(compare_releases))
        .route("/__blok/api/v1/releases/:number", get(release))
}

fn refuse(code: &str, why: impl Into<String>, category: ErrorCategory) -> Refused {
    Refused(BlokError::new(code, why, "studio.history", category))
}

fn history(state: &StudioState) -> Result<&dyn History, Refused> {
    state.history.as_deref().ok_or_else(|| {
        let why = "This app keeps no history: it has no database, or its folder is not in Git.";
        refuse("no_history", why, ErrorCategory::NotFound)
    })
}

/// The workflow somebody asked for: by its id, or by its file when the app no longer has it.
fn which<'a>(state: &'a StudioState, workflow: &'a str) -> Which<'a> {
    let source = state.workflow_sources.get(workflow);
    let gone = Some(workflow).filter(|name| name.contains('.') && !name.contains('@'));
    Which {
        id: workflow,
        file: source.map(|source| source.file.as_str()).or(gone),
    }
}

async fn read(state: &StudioState, workflow: &str, version: &str) -> Result<Value, Refused> {
    let found = history(state)?
        .read(which(state, workflow), version)
        .await?;
    found.ok_or_else(|| {
        let why = format!("\"{workflow}\" has no version {version}.");
        refuse("version_not_found", why, ErrorCategory::NotFound)
    })
}

#[derive(Debug, Deserialize)]
struct Listed {
    workflow: String,
    limit: Option<usize>,
}

async fn versions(State(state): State<StudioState>, Query(asked): Query<Listed>) -> Reply {
    let history = history(&state)?;
    let limit = asked.limit.unwrap_or(LIMIT).min(MAX_LIMIT);
    let of = which(&state, &asked.workflow);
    let versions = history.versions(of, limit).await?;
    Ok(Json(
        json!({ "workflow": asked.workflow, "source": history.source(), "versions": versions }),
    ))
}

#[derive(Debug, Deserialize)]
struct One {
    workflow: String,
    version: String,
}

async fn version(State(state): State<StudioState>, Query(asked): Query<One>) -> Reply {
    let mut found = read(&state, &asked.workflow, &asked.version).await?;
    found["version"] = json!(asked.version);
    Ok(Json(found))
}

#[derive(Debug, Deserialize)]
struct Two {
    workflow: String,
    from: String,
    to: Option<String>,
}

async fn compare(State(state): State<StudioState>, Query(asked): Query<Two>) -> Reply {
    let to = asked.to.as_deref().unwrap_or(NOW);
    let before = read(&state, &asked.workflow, &asked.from).await?;
    let after = read(&state, &asked.workflow, to).await?;
    // Git has only the text of a workflow in Rust or TypeScript.
    let known = !before["definition"].is_null() && !after["definition"].is_null();
    let changes = known.then(|| workflow_changes(&before["definition"], &after["definition"]));
    Ok(Json(json!({
        "workflow": asked.workflow, "from": asked.from, "to": to, "changes": changes,
        "before": before["text"], "after": after["text"],
    })))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Restore {
    workflow: String,
    version: String,
    /// The hash of the draft it takes the place of.
    #[serde(default)]
    draft: Option<String>,
}

/// The old version as a draft over the file as it is: nothing runs it until somebody saves it.
async fn restore(
    State(state): State<StudioState>,
    headers: Headers,
    Json(asked): Json<Restore>,
) -> Reply {
    may_act(&state, &headers)?;
    let old = read(&state, &asked.workflow, &asked.version).await?;
    let current = which(&state, &asked.workflow).file.map(str::to_owned);
    let file = current.or_else(|| old["file"].as_str().map(str::to_owned));
    let (Some(file), Some(text)) = (file, old["text"].as_str().map(str::to_owned)) else {
        let why = format!("The text of version {} is not kept.", asked.version);
        return Err(refuse("text_not_kept", why, ErrorCategory::Conflict));
    };
    let files = files_as(&state, &headers)?;
    let done = tokio::task::spawn_blocking(move || {
        // No file: the workflow was deleted since, and the draft makes it again.
        let base = match files.open(&file) {
            Ok(open) => open["hash"].as_str().map(str::to_owned),
            Err(err) if err.category == ErrorCategory::NotFound => None,
            Err(err) => return Err(err),
        };
        let written = Written {
            text,
            base,
            draft: asked.draft,
            exact: true,
            queries: BTreeMap::new(),
        };
        files.keep_draft(&file, &written)
    });
    let stopped =
        |e: tokio::task::JoinError| BlokError::unexpected(e.to_string(), "studio.history");
    Ok(Json(done.await.map_err(stopped)??))
}

fn published(state: &StudioState) -> Result<&Releases, Refused> {
    state.releases.as_deref().ok_or_else(|| {
        let why = "Releases are what blokctl serve ran on a database. Here the versions of a workflow come from Git: /history.";
        refuse("no_releases", why, ErrorCategory::NotFound)
    })
}

#[derive(Debug, Deserialize)]
struct Page {
    before: Option<i64>,
    limit: Option<usize>,
}

async fn releases(State(state): State<StudioState>, Query(page): Query<Page>) -> Reply {
    let limit = page.limit.unwrap_or(LIMIT).min(MAX_LIMIT);
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let before = page.before.unwrap_or(i64::MAX);
    let found = published(&state)?.list(before, limit).await?;
    Ok(Json(json!({ "releases": found })))
}

async fn state_of(releases: &Releases, number: i64) -> Result<Vec<Kept>, Refused> {
    let kept = releases.state(number).await?;
    let there = releases.list(number.saturating_add(1), 1).await?;
    if there
        .first()
        .is_some_and(|release| release.number == number)
    {
        return Ok(kept);
    }
    let why = format!("There is no release {number}.");
    Err(refuse("release_not_found", why, ErrorCategory::NotFound))
}

async fn release(State(state): State<StudioState>, Path(number): Path<i64>) -> Reply {
    let releases = published(&state)?;
    let kept = state_of(releases, number).await?;
    let about = releases.list(number.saturating_add(1), 1).await?;
    let of = |kind: PartKind| -> Vec<Value> {
        let ours = kept.iter().filter(|part| part.kind == kind);
        ours.map(|part| json!({ "id": part.id, "since": part.since, "file": part.about["file"] }))
            .collect()
    };
    Ok(Json(json!({
        "release": about.first(),
        "workflows": of(PartKind::Workflow),
        "nodes": of(PartKind::Node),
    })))
}

#[derive(Debug, Deserialize)]
struct Span {
    from: i64,
    to: i64,
}

async fn compare_releases(State(state): State<StudioState>, Query(span): Query<Span>) -> Reply {
    let releases = published(&state)?;
    let before = state_of(releases, span.from).await?;
    let after = state_of(releases, span.to).await?;
    let mut pairs: BTreeMap<(PartKind, &str), [Option<&Kept>; 2]> = BTreeMap::new();
    for (side, kept) in [&before, &after].into_iter().enumerate() {
        for part in kept {
            pairs.entry((part.kind, &part.id)).or_default()[side] = Some(part);
        }
    }
    let mut changed: BTreeMap<PartKind, Vec<Value>> = BTreeMap::new();
    for ((kind, id), pair) in pairs {
        let mut said = match pair {
            [Some(old), Some(new)] if old.hash == new.hash => continue,
            [Some(old), Some(new)] => changes(releases, old, new, &span).await?,
            [None, _] => json!({ "change": "added" }),
            [_, None] => json!({ "change": "removed" }),
        };
        said["id"] = json!(id);
        changed.entry(kind).or_default().push(said);
    }
    let mut of = |kind| changed.remove(&kind).unwrap_or_default();
    Ok(Json(json!({
        "from": span.from, "to": span.to,
        "workflows": of(PartKind::Workflow), "nodes": of(PartKind::Node), "files": of(PartKind::File),
    })))
}

/// What changed in one thing that both releases have.
async fn changes(
    releases: &Releases,
    old: &Kept,
    new: &Kept,
    span: &Span,
) -> Result<Value, Refused> {
    let mut said = json!({ "change": "changed" });
    if new.kind == PartKind::File {
        return Ok(said);
    }
    let read = async |number| {
        let part = Releases::read(releases, new.kind, &new.id, number).await?;
        Ok::<_, BlokError>(part.unwrap_or_default())
    };
    let (before, after) = (read(span.from).await?, read(span.to).await?);
    if new.kind == PartKind::Workflow {
        said["changes"] = json!(workflow_changes(
            &before["definition"],
            &after["definition"]
        ));
    } else {
        said["contract"] = json!(field_changes(&before["contract"], &after["contract"]));
        said["code"] = json!(old.about["code"] != new.about["code"]);
    }
    Ok(said)
}
