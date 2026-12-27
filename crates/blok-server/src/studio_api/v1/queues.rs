//! `/__blok/api/v1/queues*` and `/dead-letters`: what `/__blok/api/queues*` answers, and the dead
//! letters of every queue at once (BLOK-439).

use axum::Router;
use axum::extract::{Query, State};
use axum::routing::{get, post};
use serde::Deserialize;

use crate::studio_api::{StudioState, queues};

pub(super) fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok/api/v1/queues", get(queues::list_queues))
        .route("/__blok/api/v1/queues/:queue/dead", get(queues::list_dead))
        .route(
            "/__blok/api/v1/queues/:queue/retry",
            post(queues::retry_dead),
        )
        .route("/__blok/api/v1/dead-letters", get(all_dead))
}

#[derive(Debug, Deserialize)]
struct AllDead {
    limit: Option<u32>,
}

async fn all_dead(State(state): State<StudioState>, Query(q): Query<AllDead>) -> queues::Reply {
    queues::dead_of(&state, None, q.limit).await
}
