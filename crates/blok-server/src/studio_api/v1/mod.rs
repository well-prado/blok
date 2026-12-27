//! Studio API v1 (`/__blok/api/v1`, ADR 0073): what the new Studio reads, the same wherever it
//! runs. A field is only ever added; one that changes its meaning needs a v2. What the engine did
//! not keep is said (`kept: false`, `workflowFrom: "now"`), never guessed.

mod ai;
mod check;
mod connection_state;
mod connection_test;
pub mod connections;
pub(super) mod files;
mod graph;
mod links;
mod live;
mod nodes;
mod pauses;
mod queues;
mod run;
mod runs;
mod schedules;
mod steps;
pub mod streams;
mod test_case;
mod tests;
mod tries;

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::studio_api::StudioState;

pub fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok/api/v1", get(about))
        .route("/__blok/api/v1/runs", get(runs::list))
        .route("/__blok/api/v1/runs/count", get(runs::count))
        .route("/__blok/api/v1/runs/compare", get(runs::compare))
        .route("/__blok/api/v1/runs/export", get(runs::export))
        .route("/__blok/api/v1/runs/rerun", post(runs::rerun))
        .route("/__blok/api/v1/runs/rerun/:batch", get(runs::batch))
        .route("/__blok/api/v1/runs/delete", post(runs::delete))
        .route("/__blok/api/v1/runs/deletions", get(runs::deletions))
        .route("/__blok/api/v1/runs/:id", get(run::get_run))
        .merge(connections::router())
        .merge(files::router())
        .merge(pauses::router())
        .merge(queues::router())
        .merge(streams::router())
        .merge(tests::router())
        .route("/__blok/api/v1/schedules", get(schedules::list))
        .route("/__blok/api/v1/workflows", get(graph::list))
        .route("/__blok/api/v1/workflows/*id", get(graph::get_workflow))
        .route("/__blok/api/v1/nodes", get(nodes::list))
        .route("/__blok/api/v1/nodes/*id", get(nodes::get_node))
        .route("/__blok/api/v1/check", post(check::draft))
        .route("/__blok/api/v1/try", post(tries::try_out))
        .route("/__blok/api/v1/live", get(live::follow))
        .route("/__blok/api/v1/map", get(graph::map))
        .route("/__blok/api/v1/ai/usage", get(ai::usage))
}

/// Which BLOK answers and what a caller may do here, so Studio turns the rest off with a reason
/// instead of failing at the click.
async fn about(State(state): State<StudioState>) -> Json<Value> {
    // `blokctl` finds the `dev` of a folder by it.
    let instance = state.files.as_ref().map(|files| files.instance());
    Json(json!({
        "api": 1,
        "blok": env!("CARGO_PKG_VERSION"),
        "instance": instance,
        "signIn": state.require_auth,
        "can": {
            "see": true,
            "operate": state.journal.is_some(),
            "seeValues": true,
            "edit": state.files.is_some(),
            "test": state.tests.is_some(),
            "try": state.files.is_some() && state.trace_store.is_some(),
        },
        "keeps": {
            "history": state.trace_store.is_some(),
            "stepOutputs": if state.journal.is_some() { "durable" } else { "none" },
            // The input of every step, and what a run without a journal returned.
            "stepValues": state.engine.keeps_values().as_str(),
        },
    }))
}
