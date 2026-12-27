//! `/__blok/api/v1/publish` (BLOK-458): what was saved in the project's repository and is not
//! deployed yet, with its problems and its tests, and the way to publish it or let it go.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::routing::get;
use axum::{Json, Router};
use blok_domain::{BlokError, ErrorCategory, Problem};
use serde::Deserialize;
use serde_json::{Value, json};

use super::check;
use super::files::{Headers, Refused, Reply, may_act};
use crate::studio_api::StudioState;
use crate::studio_api::publish::{How, Publish, Publisher, Waiting};

const NODE: &str = "studio.publish";

pub(super) fn router() -> Router<StudioState> {
    Router::new()
        .route(
            "/__blok/api/v1/publish",
            get(waiting).post(publish).delete(discard),
        )
        .route("/__blok/api/v1/publish/files/*file", get(file))
}

fn publisher(state: &StudioState) -> Result<Arc<dyn Publisher>, Refused> {
    state.publisher.clone().ok_or_else(|| {
        let why = match &state.files {
            Some(_) => "What you save here is in the project's folder: send it with your own Git.",
            None => {
                "This Studio does not know the project's repository. Say which one it is in blok.json \"studio\": { \"git\": { \"repository\": \"owner/name\" } }, with a connection that holds its token."
            }
        };
        let category = ErrorCategory::Configuration;
        Refused(BlokError::new("read_only", why, NODE, category))
    })
}

async fn waiting(State(state): State<StudioState>) -> Reply {
    let found = publisher(&state)?.waiting().await?;
    Ok(Json(checked(&state, found).await?.0))
}

/// The answer with the problems `blokctl check` finds in it, and whether one stops the app.
async fn checked(state: &StudioState, found: Waiting) -> Result<(Value, bool), BlokError> {
    let Waiting {
        mut answer,
        workflows,
        queries,
    } = found;
    let state = state.clone();
    let look = move || check::problems(state, &workflows, &queries);
    let problems = tokio::task::spawn_blocking(look).await;
    let problems = problems.map_err(|e| BlokError::unexpected(e.to_string(), NODE))?;
    let broken = problems.iter().any(Problem::is_error);
    answer["problems"] = json!(problems);
    Ok((answer, broken))
}

async fn file(State(state): State<StudioState>, Path(file): Path<String>) -> Reply {
    Ok(Json(publisher(&state)?.file(&file).await?))
}

async fn publish(
    State(state): State<StudioState>,
    headers: Headers,
    Json(ask): Json<Publish>,
) -> Reply {
    let way = publisher(&state)?;
    may_act(&state, &headers)?;
    let how = ask.how.unwrap_or_else(|| way.usual());
    if how == How::Merge && !ask.anyway {
        let (answer, broken) = checked(&state, way.waiting().await?).await?;
        let state = answer["tests"]["state"].as_str().unwrap_or_default();
        if broken || matches!(state, "failed" | "running") {
            let why = if broken {
                "A workflow in it does not load. Fix it before you publish."
            } else if state == "running" {
                "Its tests are still running. Wait for them before you publish."
            } else {
                "Its tests failed. Look at them before you publish."
            };
            let err = BlokError::new("not_ready", why, NODE, ErrorCategory::Conflict);
            let details = json!({ "problems": answer["problems"], "tests": answer["tests"] });
            return Err(err.with_details(details).into());
        }
    }
    let ask = Publish {
        how: Some(how),
        ..ask
    };
    Ok(Json(way.publish(who(&headers), &ask).await?))
}

fn who(headers: &Headers) -> &str {
    headers.who.as_deref().unwrap_or("Studio")
}

#[derive(Debug, Deserialize)]
struct Seen {
    head: String,
}

async fn discard(
    State(state): State<StudioState>,
    headers: Headers,
    Query(seen): Query<Seen>,
) -> Reply {
    let way = publisher(&state)?;
    may_act(&state, &headers)?;
    Ok(Json(way.discard(who(&headers), &seen.head).await?))
}
