//! Studio's edge panel API (`/__blok/api/edge`): the routes, upstream health, certificates and
//! their expiry of the edge `blokctl serve` runs in front of the app (`blok.json` `"edge"`), or
//! `{"enabled": false}` when it runs none.

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::studio_api::StudioState;

/// Where the edge panel reads its state; `blokctl` implements it over `blok-router`.
#[async_trait::async_trait]
pub trait EdgeStatus: Send + Sync {
    /// The status document (`enabled`, `routes`, `certificates`, `acme`, `lastError`, ...).
    async fn status(&self) -> Value;
}

pub fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok/edge", get(get_edge))
        .route("/__blok/api/edge", get(get_edge))
}

async fn get_edge(State(state): State<StudioState>) -> Json<Value> {
    match &state.edge {
        Some(edge) => Json(edge.status().await),
        None => Json(json!({
            "enabled": false,
            "message": "The edge is off: add an \"edge\" section to blok.json and blokctl serve \
                        listens on :443 and :80 in front of the app.",
        })),
    }
}
