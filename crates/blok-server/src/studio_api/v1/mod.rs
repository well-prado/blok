//! The versioned Studio API (`/__blok/api/v1`).

pub mod connections;

use axum::Router;

use crate::studio_api::StudioState;

pub fn router() -> Router<StudioState> {
    connections::router()
}
