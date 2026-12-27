//! `POST /__blok/api/v1/ask`: a workflow asked for in words, with the person's own AI model
//! (BLOK-451), and `/ai/key`, the account it is asked with. Only under `blokctl dev`.

use std::sync::Arc;

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use blok_domain::{BlokError, ErrorCategory};
use serde_json::{Value, json};

use super::check;
use super::files::{Headers, Refused, Reply, may_act};
use crate::studio_api::StudioState;
use crate::studio_api::ask::{Account, Ask, Assistant, Callable, Known};

pub(super) fn router() -> Router<StudioState> {
    Router::new()
        .route(
            "/__blok/api/v1/ai/key",
            get(account).put(keep).delete(forget),
        )
        .route("/__blok/api/v1/ask", post(write))
}

fn assistant(state: &StudioState) -> Result<Arc<dyn Assistant>, Refused> {
    state.assistant.clone().ok_or_else(|| {
        let why = "This app runs what was deployed. Ask where the project is, with blokctl dev.";
        let category = ErrorCategory::Configuration;
        Refused(BlokError::new("read_only", why, "studio.ask", category))
    })
}

fn sent(answer: Result<Value, BlokError>) -> Reply {
    answer.map(Json).map_err(Refused)
}

async fn account(State(state): State<StudioState>) -> Reply {
    sent(assistant(&state)?.account())
}

async fn keep(
    State(state): State<StudioState>,
    headers: Headers,
    Json(account): Json<Account>,
) -> Reply {
    may_act(&state, &headers)?;
    sent(assistant(&state)?.keep(&account))
}

async fn forget(State(state): State<StudioState>, headers: Headers) -> Reply {
    may_act(&state, &headers)?;
    sent(assistant(&state)?.forget())
}

async fn write(State(state): State<StudioState>, headers: Headers, Json(ask): Json<Ask>) -> Reply {
    may_act(&state, &headers)?;
    let assistant = assistant(&state)?;
    let known = known(&state, &ask.file);
    sent(assistant.write(ask, known).await)
}

fn known(state: &StudioState, file: &str) -> Known {
    let of_file = |id: &String| {
        let source = state.workflow_sources.get(id);
        source.is_some_and(|source| source.file == file)
    };
    let others = state.workflows.iter().filter(|(id, _)| !of_file(id));
    let workflows = others.map(|(id, workflow)| Callable {
        id: id.clone(),
        description: workflow.description.clone(),
        input: workflow.input.as_ref().map(|input| json!(input)),
    });
    let connections = state.shelf.as_ref().and_then(|shelf| shelf.connected());
    let (of, file) = (state.clone(), file.to_owned());
    Known {
        nodes: Arc::clone(&state.contracts),
        workflows: workflows.collect(),
        connections: connections.unwrap_or_default().into_iter().collect(),
        check: Arc::new(move |text| check::text(&of, &file, text)),
    }
}
