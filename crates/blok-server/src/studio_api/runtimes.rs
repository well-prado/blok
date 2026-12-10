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
    if let Some(cached) = state.cached_runtimes.get() {
        return (StatusCode::OK, Json(cached.clone()));
    }
    let mgr = state.runtime_manager.clone();
    let probe = state.binary_probe.clone();
    let project_rts = state.project_runtimes.clone();
    let payload = tokio::task::spawn_blocking(move || {
        let host_runtimes = mgr.discover_host_runtimes(probe.as_ref());
        let project_readiness = mgr.check_project_readiness(&project_rts, probe.as_ref());
        json!({
            "projectReadiness": project_readiness,
            "availableOnHost": host_runtimes,
        })
    })
    .await
    .unwrap_or_else(|_| json!({ "error": "runtime_probe_failed" }));
    let _ = state.cached_runtimes.set(payload.clone());
    (StatusCode::OK, Json(payload))
}
