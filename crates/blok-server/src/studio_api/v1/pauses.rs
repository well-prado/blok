//! `/__blok/api/v1/pauses`: the workflows whose triggers start nothing for now, pausing one and
//! letting it start again (BLOK-448).

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, put};
use axum::{Extension, Json, Router};
use blok_domain::{BlokError, Principal};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::studio_api::StudioState;

type Reply = (StatusCode, Json<Value>);

pub(super) fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok/api/v1/pauses", get(list))
        .route("/__blok/api/v1/pauses/*workflow", put(pause).delete(resume))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PauseBody {
    reason: Option<String>,
}

async fn list(State(state): State<StudioState>) -> Reply {
    match state.engine.paused().await {
        Ok(pauses) => (StatusCode::OK, Json(json!({ "pauses": pauses }))),
        Err(err) => refused(&err),
    }
}

async fn pause(
    State(state): State<StudioState>,
    Path(id): Path<String>,
    principal: Option<Extension<Principal>>,
    body: Bytes,
) -> Reply {
    let text: &[u8] = if body.is_empty() { b"{}" } else { &body };
    let Ok(asked) = serde_json::from_slice::<PauseBody>(text) else {
        let message = "Send {\"reason\": \"...\"}, or nothing.";
        let body = json!({ "error": "invalid_request", "message": message });
        return (StatusCode::BAD_REQUEST, Json(body));
    };
    let Some((_, workflow)) = state.workflows.iter().find(|(known, _)| *known == id) else {
        let message = format!("No workflow \"{id}\" is loaded.");
        let body = json!({ "error": "workflow_not_found", "message": message });
        return (StatusCode::NOT_FOUND, Json(body));
    };
    if workflow.trigger.is_none() {
        let message = format!("\"{id}\" has no trigger: only other workflows start it.");
        let body = json!({ "error": "no_trigger", "message": message });
        return (StatusCode::CONFLICT, Json(body));
    }
    let by = principal.map(|Extension(who)| who.subject);
    match state.engine.pause(&id, by, asked.reason).await {
        Ok(pause) => (StatusCode::OK, Json(json!(pause))),
        Err(err) => refused(&err),
    }
}

/// A workflow no longer loaded is resumed too, so its pause does not wait for it to come back.
async fn resume(State(state): State<StudioState>, Path(id): Path<String>) -> Reply {
    match state.engine.resume(&id).await {
        Ok(was) => (
            StatusCode::OK,
            Json(json!({ "workflow": id, "resumed": was })),
        ),
        Err(err) => refused(&err),
    }
}

fn refused(err: &BlokError) -> Reply {
    let status = if err.code == "metadata_store_not_configured" {
        StatusCode::NOT_IMPLEMENTED
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    };
    let body = json!({ "error": err.code, "message": err.message });
    (status, Json(body))
}
