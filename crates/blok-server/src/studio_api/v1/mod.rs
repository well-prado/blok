//! Studio API v1 (`/__blok/api/v1`, ADR 0073): what the new Studio reads, the same wherever it
//! runs. A field is only ever added; one that changes its meaning needs a v2. What the engine did
//! not keep is said (`kept: false`, `workflowFrom: "now"`), never guessed.

mod ai;
mod ask;
mod check;
mod connection_state;
mod connection_test;
pub mod connections;
pub(super) mod files;
pub(crate) mod graph;
mod history;
mod keys;
mod links;
mod live;
mod nodes;
mod notices;
mod pauses;
mod plans;
mod publish;
mod queues;
mod run;
mod run_schedules;
mod runs;
mod schedules;
mod search;
mod steps;
pub mod streams;
mod tables;
mod test_case;
mod tests;
mod tries;
mod words;

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use blok_engine::studio_access::Permission;
use serde_json::{Value, json};

use crate::studio_api::StudioState;
use crate::studio_api::access::Caller;
use crate::studio_api::access::sign_in::sign_in_first;
use crate::studio_api::apart::App;
use crate::studio_api::ask::Person;

use self::ask::Asker;
pub(super) use self::ask::{CheckRoom, KeptByBrowser};
pub(super) use runs::DELETIONS;

pub fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok/api/v1", get(about))
        .route("/__blok/api/v1/runs", get(runs::list))
        .route("/__blok/api/v1/runs/count", get(runs::count))
        .route("/__blok/api/v1/runs/schedules", get(run_schedules::list))
        .route("/__blok/api/v1/runs/compare", get(runs::compare))
        .route("/__blok/api/v1/runs/export", get(runs::export))
        .route("/__blok/api/v1/runs/rerun", post(runs::rerun))
        .route("/__blok/api/v1/runs/rerun/:batch", get(runs::batch))
        .route("/__blok/api/v1/runs/delete", post(runs::delete))
        .route("/__blok/api/v1/runs/deletions", get(runs::deletions))
        .route("/__blok/api/v1/runs/:id", get(run::get_run))
        .merge(ask::router())
        .merge(connections::router())
        .merge(files::router())
        .merge(history::router())
        .merge(notices::router())
        .merge(publish::router())
        .merge(keys::router())
        .merge(pauses::router())
        .merge(plans::router())
        .merge(queues::router())
        .merge(streams::router())
        .merge(tables::router())
        .merge(tests::router())
        .route("/__blok/api/v1/search", get(search::find))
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

/// What a caller may do here: what its key opens, of what this process has. In `dev` nobody signs
/// in, and everything it has is open.
fn can(state: &StudioState, caller: Option<&Caller>, person: &Person) -> Value {
    let may = |permission| caller.is_none_or(|c| c.may(permission));
    let (operate, edit) = (may(Permission::Operate), may(Permission::Edit));
    let values = may(Permission::SeeValues);
    let here = state.files.as_ref().is_some_and(|f| f.stays_here());
    let tries = here && state.trace_store.is_some();
    json!({
        "see": may(Permission::See),
        "operate": operate && state.journal.is_some(),
        "seeValues": values,
        "seeTables": may(Permission::SeeTables) && state.tables.is_some(),
        "edit": edit && state.files.is_some(),
        "ask": edit && state.assistant.as_ref().is_some_and(|with| with.account(person)["set"] == true),
        // The rest of the project: its blocks, settings, panels and what is brought into it.
        "build": edit && here,
        "test": edit && values && state.tests.is_some(),
        "try": edit && values && tries,
        "publish": edit && state.publisher.is_some(),
        "keys": caller.is_some_and(Caller::keeps_keys),
    })
}

/// Which BLOK answers and what a caller may do here, so Studio turns the rest off with a reason
/// instead of failing at the click. Before a sign-in it says only that there is one.
async fn about(
    State(state): State<StudioState>,
    caller: Option<Extension<Caller>>,
    Asker(person): Asker,
) -> Json<Value> {
    let caller = caller.map(|Extension(caller)| caller);
    if state.require_auth && caller.is_none() {
        return sign_in_first();
    }
    // `blokctl` finds the `dev` of a folder by it.
    let instance = state.files.as_ref().map(|files| files.instance());
    let key = caller.as_ref().and_then(|c| c.key.as_ref());
    let mut can = can(&state, caller.as_ref(), &person);
    let operate = can["operate"] == true;
    let off = why_nobody_operates(&state).await;
    can["operate"] = json!(operate && off.is_none());
    Json(json!({
        "api": 1,
        "app": state.app,
        "blok": env!("CARGO_PKG_VERSION"),
        "instance": instance,
        "signIn": state.require_auth,
        "signedIn": true,
        // Where the page gets another ticket before this session ends.
        "ticketsFrom": state.tickets_from.as_deref(),
        // What such a Studio has of the app besides its database.
        "shows": state.tickets_from.is_some().then(|| json!({
            "connections": state.connections.is_some(),
            "panels": state.observability.runs.is_some(),
        })),
        "who": caller.as_ref().map(|c| json!({
            "name": c.who,
            "keyId": key.map(|key| &key.id),
            "expiresAtMs": c.until_ms,
            // By this clock: a browser's may be minutes off.
            "expiresInMs": c.until_ms.map(|end| end.saturating_sub(state.clock.now_ms())),
        })),
        "can": can,
        // Why something a key allows is off here.
        "reasons": { "operate": off.filter(|_| operate) },
        "keeps": {
            "history": state.trace_store.is_some(),
            "stepOutputs": if state.journal.is_some() { "durable" } else { "none" },
            // The input of every step, and what a run without a journal returned.
            "stepValues": state.engine.keeps_values().as_str(),
        },
    }))
}

/// Where Studio is not in the app's process, acting takes a process of the app that has workers.
async fn why_nobody_operates(state: &StudioState) -> Option<&'static str> {
    let apart = state.apart.as_ref()?;
    apart.app().await.map_or(Some("app_away"), App::why_not)
}
