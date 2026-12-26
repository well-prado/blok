//! Studio API v1 (`/__blok/api/v1`, ADR 0073): what the new Studio reads, the same wherever it
//! runs. A field is only ever added; one that changes its meaning needs a v2. What the engine did
//! not keep is said (`kept: false`, `workflowFrom: "now"`), never guessed.

mod ai;
mod check;
pub mod connections;
mod graph;
mod links;
mod live;
mod nodes;
mod run;
mod steps;

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::studio_api::StudioState;

pub fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok/api/v1", get(about))
        .route("/__blok/api/v1/runs/:id", get(run::get_run))
        .merge(connections::router())
        .route("/__blok/api/v1/workflows", get(graph::list))
        .route("/__blok/api/v1/workflows/*id", get(graph::get_workflow))
        .route("/__blok/api/v1/nodes", get(nodes::list))
        .route("/__blok/api/v1/nodes/*id", get(nodes::get_node))
        .route("/__blok/api/v1/check", post(check::draft))
        .route("/__blok/api/v1/live", get(live::follow))
        .route("/__blok/api/v1/map", get(graph::map))
        .route("/__blok/api/v1/ai/usage", get(ai::usage))
}

/// Which BLOK answers and what a caller may do here, so Studio turns the rest off with a reason
/// instead of failing at the click.
async fn about(State(state): State<StudioState>) -> Json<Value> {
    Json(json!({
        "api": 1,
        "blok": env!("CARGO_PKG_VERSION"),
        "signIn": state.require_auth,
        "can": {
            "see": true,
            "operate": state.journal.is_some(),
            "seeValues": true,
            "edit": false,
        },
        "keeps": {
            "history": state.trace_store.is_some(),
            "stepOutputs": if state.journal.is_some() { "durable" } else { "none" },
            // The input of every step, and what a run without a journal returned.
            "stepValues": state.engine.keeps_values().as_str(),
        },
    }))
}
