//! `/__blok/api/v1/plans`: bringing something new into the project, its files seen before they are
//! written (BLOK-446). `/catalog` is what there is to bring, `/languages` what a node may be
//! written in here, `/source/<file>` a file as it is.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use blok_domain::{BlokError, ErrorCategory};
use serde::Deserialize;
use serde_json::{Value, json};

use super::files::{Headers, Refused, Reply, may_act};
use crate::studio_api::StudioState;
use crate::studio_api::files::QueryText;
use crate::studio_api::plans::{Ask, ProjectPlans};

pub(super) fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok/api/v1/plans", get(list).post(make))
        .route("/__blok/api/v1/plans/:id", get(read).delete(discard))
        .route("/__blok/api/v1/plans/:id/files/*file", get(file).put(edit))
        .route("/__blok/api/v1/plans/:id/apply", post(apply))
        .route("/__blok/api/v1/plans/:id/undo", post(undo))
        .route("/__blok/api/v1/source/*file", get(source))
        .route("/__blok/api/v1/settings", get(settings))
        .route("/__blok/api/v1/catalog", get(catalog))
        .route("/__blok/api/v1/languages", get(languages))
}

fn plans(state: &StudioState) -> Result<Arc<dyn ProjectPlans>, Refused> {
    state.plans.clone().ok_or_else(|| {
        let why = "This app runs what was deployed. Change it where the project is, with blokctl dev, and send it here through Git.";
        let category = ErrorCategory::Configuration;
        Refused(BlokError::new("read_only", why, "studio.plans", category))
    })
}

fn sent(answer: Result<Value, BlokError>) -> Reply {
    answer.map(Json).map_err(Refused)
}

async fn list(State(state): State<StudioState>) -> Reply {
    sent(plans(&state)?.list().await)
}

async fn make(State(state): State<StudioState>, headers: Headers, Json(ask): Json<Ask>) -> Reply {
    may_act(&state, &headers)?;
    sent(plans(&state)?.make(ask).await)
}

async fn read(State(state): State<StudioState>, Path(id): Path<String>) -> Reply {
    sent(plans(&state)?.read(id).await)
}

async fn file(State(state): State<StudioState>, Path((id, file)): Path<(String, String)>) -> Reply {
    sent(plans(&state)?.file(id, file).await)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Written {
    text: String,
}

async fn edit(
    State(state): State<StudioState>,
    Path((id, file)): Path<(String, String)>,
    headers: Headers,
    Json(written): Json<Written>,
) -> Reply {
    may_act(&state, &headers)?;
    sent(plans(&state)?.edit(id, file, written.text).await)
}

/// What the project is set to. A published app shows it and changes nothing: its settings came
/// with it, through Git.
async fn settings(State(state): State<StudioState>) -> Reply {
    let Some(settings) = &state.settings else {
        let why = "This server was not started on a project.";
        let category = ErrorCategory::Configuration;
        return Err(Refused(BlokError::new(
            "no_project",
            why,
            "studio.settings",
            category,
        )));
    };
    let mut answer = settings.read();
    let newest = state.shelf.as_ref().and_then(|shelf| shelf.newer_blok());
    answer["blok"]["newest"] = json!(newest);
    Ok(Json(answer))
}

async fn apply(
    State(state): State<StudioState>,
    Path(id): Path<String>,
    headers: Headers,
) -> Reply {
    may_act(&state, &headers)?;
    sent(plans(&state)?.apply(id).await)
}

async fn undo(State(state): State<StudioState>, Path(id): Path<String>, headers: Headers) -> Reply {
    may_act(&state, &headers)?;
    sent(plans(&state)?.undo(id).await)
}

async fn discard(
    State(state): State<StudioState>,
    Path(id): Path<String>,
    headers: Headers,
) -> Reply {
    may_act(&state, &headers)?;
    sent(plans(&state)?.discard(id).await)
}

/// The queries where a save goes, when that is not the folder the app runs from.
pub(super) async fn saved_queries(
    state: &StudioState,
) -> Result<Option<BTreeMap<String, QueryText>>, BlokError> {
    let Some(files) = state.files.clone() else {
        return Ok(None);
    };
    let read = tokio::task::spawn_blocking(move || files.queries()).await;
    read.map_err(|e| BlokError::unexpected(e.to_string(), "studio.plans"))?
}

async fn source(State(state): State<StudioState>, Path(file): Path<String>) -> Reply {
    if let Some(name) = file
        .strip_prefix("queries/")
        .and_then(|f| f.strip_suffix(".sql"))
        && let Some(mut saved) = saved_queries(&state).await?
    {
        let one = saved.remove(name).ok_or_else(|| {
            let why = format!("The project has no {file}.");
            BlokError::new("not_found", why, "studio.plans", ErrorCategory::NotFound)
        })?;
        return Ok(Json(
            json!({ "file": file, "hash": one.base, "text": one.text }),
        ));
    }
    // The screen reads the access rules of a published app from it (BLOK-710).
    if file == "blok.json"
        && let Some(files) = state.files.clone()
    {
        let read = tokio::task::spawn_blocking(move || files.settings()).await;
        let read = read.map_err(|e| BlokError::unexpected(e.to_string(), "studio.plans"))?;
        if let Some(one) = read? {
            return Ok(Json(
                json!({ "file": file, "hash": one.base, "text": one.text }),
            ));
        }
    }
    sent(plans(&state)?.source(file).await)
}

/// The blocks that come with BLOK, and the connectors and recipes of its catalog, each with whether
/// the project has it.
async fn catalog(State(state): State<StudioState>) -> Reply {
    plans(&state)?;
    let Some(shelf) = state.shelf.clone() else {
        return Ok(Json(
            json!({ "blocks": [], "connectors": [], "recipes": [] }),
        ));
    };
    let read = tokio::task::spawn_blocking(move || shelf.packs()).await;
    let stopped = |e: tokio::task::JoinError| BlokError::unexpected(e.to_string(), "studio.plans");
    sent(read.map_err(stopped))
}

/// Looked for anew each time: whoever installs a language comes back to see it here.
async fn languages(State(state): State<StudioState>) -> Reply {
    let manager = Arc::clone(&state.runtime_manager);
    let probe = Arc::clone(&state.binary_probe);
    let look = move || manager.discover_host_runtimes(probe.as_ref());
    let found = tokio::task::spawn_blocking(look).await;
    let stopped = |e: tokio::task::JoinError| BlokError::unexpected(e.to_string(), "studio.plans");
    let found = found.map_err(stopped).map_err(Refused)?;
    let languages: Vec<Value> = found
        .iter()
        .map(|report| {
            let mut row = json!(report);
            row["enabled"] = json!(
                state
                    .project_runtimes
                    .enabled
                    .contains_key(&report.runtime_id)
            );
            row
        })
        .collect();
    Ok(Json(json!({ "languages": languages })))
}
