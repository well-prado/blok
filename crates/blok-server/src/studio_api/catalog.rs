//! Studio Catalog API (`/__blok/health`, `/__blok/workflows*`, `/__blok/nodes`, `/__blok/environments`).
//!
//! Matches the exact contract expected by `apps/studio/src/lib/api.ts` for lossless Blok 3 IR inspection.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::studio_api::StudioState;

pub fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok/health", get(studio_health))
        .route("/__blok/workflows", get(list_workflows))
        .route("/__blok/workflows/:name", get(get_workflow))
        .route("/__blok/nodes", get(list_nodes))
        .route("/__blok/environments", get(list_environments))
}

async fn studio_health(State(state): State<StudioState>) -> (StatusCode, Json<Value>) {
    (
        StatusCode::OK,
        Json(json!({
            "status": "ok",
            "version": env!("CARGO_PKG_VERSION"),
            "engine": "rust",
            "workflows": state.workflows.len(),
            "nodes": state.contracts.len(),
            "hasTraceStore": state.trace_store.is_some(),
            "hasJournal": state.journal.is_some(),
        })),
    )
}

async fn list_workflows(State(state): State<StudioState>) -> (StatusCode, Json<Value>) {
    let items: Vec<Value> = state
        .workflows
        .iter()
        .map(|(id, wf)| {
            json!({
                "id": id,
                "name": wf.name,
                "version": wf.version,
                "description": wf.description,
                "trigger": wf.trigger,
                "stepsCount": wf.steps.len(),
            })
        })
        .collect();
    (StatusCode::OK, Json(json!({ "workflows": items })))
}

async fn get_workflow(
    State(state): State<StudioState>,
    Path(name): Path<String>,
) -> (StatusCode, Json<Value>) {
    let found = state
        .workflows
        .iter()
        .find(|(id, wf)| id == &name || wf.name == name);
    match found {
        Some((id, wf)) => (StatusCode::OK, Json(json!({ "id": id, "workflow": wf }))),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "workflow_not_found", "name": name })),
        ),
    }
}

async fn list_nodes(State(state): State<StudioState>) -> (StatusCode, Json<Value>) {
    (
        StatusCode::OK,
        Json(json!({ "nodes": state.contracts.as_ref() })),
    )
}

async fn list_environments() -> (StatusCode, Json<Value>) {
    (
        StatusCode::OK,
        Json(json!({
            "environments": [{ "name": "local", "active": true }]
        })),
    )
}
