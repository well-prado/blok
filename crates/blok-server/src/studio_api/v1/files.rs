//! Workflow files, their drafts and their drawing (BLOK-442). Whatever writes needs the key
//! `blokctl dev` made when it started, in `x-blok-studio-key`: a page of another site, or another
//! user of the machine, cannot know it.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use blok_domain::{BlokError, ErrorCategory};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::studio_api::StudioState;
use crate::studio_api::files::{Change, ProjectFiles, Written};

const KEY_HEADER: &str = "x-blok-studio-key";

pub fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok/api/v1/files/*file", get(open).put(save))
        .route("/__blok/api/v1/drafts", get(drafts))
        .route(
            "/__blok/api/v1/drafts/*file",
            put(keep_draft).delete(drop_draft),
        )
        .route("/__blok/api/v1/changes", post(change))
        .route("/__blok/api/v1/layout/*file", get(layout).put(set_layout))
}

pub(super) type Reply = Result<Json<Value>, Refused>;

pub(in crate::studio_api) struct Refused(pub(super) BlokError);

impl From<BlokError> for Refused {
    fn from(err: BlokError) -> Self {
        Self(err)
    }
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        let err = self.0;
        let status = match (err.code.as_str(), err.category) {
            ("read_only", _) => StatusCode::NOT_IMPLEMENTED,
            ("wrong_key", _) => StatusCode::FORBIDDEN,
            ("ai_unavailable", _) => StatusCode::BAD_GATEWAY,
            (_, ErrorCategory::NotFound) => StatusCode::NOT_FOUND,
            (_, ErrorCategory::Conflict) => StatusCode::CONFLICT,
            (_, ErrorCategory::Validation | ErrorCategory::Configuration) => {
                StatusCode::UNPROCESSABLE_ENTITY
            }
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let mut body = json!({ "error": err.code, "message": err.message });
        if let Some(Value::Object(details)) = err.extra.and_then(|extra| extra.details) {
            for (key, value) in details {
                body[key] = value;
            }
        }
        (status, Json(body)).into_response()
    }
}

fn wrong_key() -> BlokError {
    let why = "This page may read, not write. Open Studio from the terminal again: the key changes each time blokctl dev starts.";
    BlokError::new("wrong_key", why, "studio.files", ErrorCategory::Permission)
}

pub(in crate::studio_api) fn files(state: &StudioState) -> Result<Arc<dyn ProjectFiles>, Refused> {
    state.files.clone().ok_or_else(|| {
        let why = "This app runs what was deployed. Edit the workflow where the project is, with blokctl dev, and send it here through Git.";
        let category = ErrorCategory::Configuration;
        Refused(BlokError::new("read_only", why, "studio.files", category))
    })
}

/// Runs `work` away from the requests: it reads and writes files.
async fn with_files(
    state: &StudioState,
    work: impl FnOnce(&dyn ProjectFiles) -> Result<Value, BlokError> + Send + 'static,
) -> Reply {
    let files = files(state)?;
    let done = tokio::task::spawn_blocking(move || work(files.as_ref())).await;
    let stopped = |e: tokio::task::JoinError| BlokError::unexpected(e.to_string(), "studio.files");
    done.map_err(stopped)
        .and_then(|done| done)
        .map(Json)
        .map_err(Refused)
}

/// The same for what writes, once the key is the right one.
async fn write(
    state: &StudioState,
    headers: &Headers,
    work: impl FnOnce(&dyn ProjectFiles) -> Result<Value, BlokError> + Send + 'static,
) -> Reply {
    may_act(state, headers)?;
    with_files(state, work).await
}

/// Refuses who does not have the key of this `blokctl dev`.
pub(in crate::studio_api) fn may_act(
    state: &StudioState,
    headers: &Headers,
) -> Result<(), Refused> {
    let key = headers.get(KEY_HEADER).and_then(|key| key.to_str().ok());
    if files(state)?.allows(key.unwrap_or_default()) {
        return Ok(());
    }
    Err(Refused(wrong_key()))
}

pub(super) type Headers = axum::http::HeaderMap;

async fn open(State(state): State<StudioState>, Path(file): Path<String>) -> Reply {
    with_files(&state, move |files| files.open(&file)).await
}

async fn save(
    State(state): State<StudioState>,
    Path(file): Path<String>,
    headers: Headers,
    Json(written): Json<Written>,
) -> Reply {
    write(&state, &headers, move |files| files.save(&file, &written)).await
}

async fn drafts(State(state): State<StudioState>) -> Reply {
    with_files(&state, |files| Ok(json!({ "drafts": files.drafts()? }))).await
}

async fn keep_draft(
    State(state): State<StudioState>,
    Path(file): Path<String>,
    headers: Headers,
    Json(written): Json<Written>,
) -> Reply {
    write(&state, &headers, move |files| {
        files.keep_draft(&file, &written)
    })
    .await
}

#[derive(Debug, Deserialize)]
struct Known {
    draft: String,
}

async fn drop_draft(
    State(state): State<StudioState>,
    Path(file): Path<String>,
    headers: Headers,
    Query(known): Query<Known>,
) -> Reply {
    write(&state, &headers, move |files| {
        files.drop_draft(&file, &known.draft)
    })
    .await
}

async fn change(
    State(state): State<StudioState>,
    headers: Headers,
    Json(change): Json<Change>,
) -> Reply {
    write(&state, &headers, move |files| files.change(&change)).await
}

async fn layout(State(state): State<StudioState>, Path(file): Path<String>) -> Reply {
    with_files(&state, move |files| files.layout(&file)).await
}

async fn set_layout(
    State(state): State<StudioState>,
    Path(file): Path<String>,
    headers: Headers,
    Json(layout): Json<Value>,
) -> Reply {
    write(&state, &headers, move |files| {
        files.set_layout(&file, &layout)
    })
    .await
}
