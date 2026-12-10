//! Studio Pluggable Runtimes & Host Readiness API (`/__blok/runtimes` & `/__blok/api/runtimes`).

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::studio_api::StudioState;

pub fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok/runtimes", get(get_runtimes))
        .route("/__blok/api/runtimes", get(get_runtimes))
}

async fn get_runtimes(State(state): State<StudioState>) -> (StatusCode, Json<Value>) {
    let host_runtimes = state
        .runtime_manager
        .discover_host_runtimes(state.binary_probe.as_ref());
    let project_readiness = state
        .runtime_manager
        .check_project_readiness(&state.project_runtimes, state.binary_probe.as_ref());
    (
        StatusCode::OK,
        Json(json!({
            "projectReadiness": project_readiness,
            "availableOnHost": host_runtimes,
        })),
    )
}
