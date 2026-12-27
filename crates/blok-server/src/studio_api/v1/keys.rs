//! `/__blok/api/v1/keys` and `/audit`: the keys that open this Studio, and who did what with them
//! (BLOK-454). Both ask for a key that keeps the others.

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Extension, Json, Router};
use blok_domain::{BlokError, ErrorCategory};
use blok_engine::studio_access::{
    ActSearch, Permission, StudioKey, USUAL_LIFE, ends_at, secret_hash,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::studio_api::StudioState;
use crate::studio_api::access::{Caller, refuse, store};

const PAGE: u32 = 50;
const PAGE_MAX: u32 = 200;

pub(super) fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok/api/v1/keys", get(list).post(create))
        .route("/__blok/api/v1/keys/:id", delete(cancel))
        .route("/__blok/api/v1/audit", get(audit))
}

fn no_keys() -> Response {
    let message = "This Studio opens without a key. Keys are of the Studio of a server.";
    refuse(StatusCode::CONFLICT, "no_sign_in", message)
}

fn failed(err: &BlokError) -> Response {
    let status = if err.category == ErrorCategory::Validation {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    };
    refuse(status, &err.code, &err.message)
}

fn shown(key: &StudioKey, now_ms: u64) -> Value {
    let mut row = json!(key);
    row["state"] = json!(if key.cancelled_at_ms.is_some() {
        "cancelled"
    } else if key.opens(now_ms) {
        "active"
    } else {
        "expired"
    });
    row
}

async fn list(State(state): State<StudioState>) -> Response {
    let Some(access) = store(&state) else {
        return no_keys();
    };
    let now = state.clock.now_ms();
    match access.keys().await {
        Ok(keys) => {
            let keys: Vec<Value> = keys.iter().map(|key| shown(key, now)).collect();
            Json(json!({ "keys": keys, "now": now })).into_response()
        }
        Err(err) => failed(&err),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewKey {
    name: String,
    can: Vec<Permission>,
    /// `30d`, `12h`, or `never`.
    #[serde(default = "usual_life")]
    expires: String,
}

fn usual_life() -> String {
    USUAL_LIFE.to_owned()
}

async fn create(
    State(state): State<StudioState>,
    Extension(caller): Extension<Caller>,
    body: Bytes,
) -> Response {
    let Some(access) = store(&state) else {
        return no_keys();
    };
    let Ok(asked) = serde_json::from_slice::<NewKey>(&body) else {
        let message = "Send {\"name\": \"Ana\", \"can\": [\"see\", \"seeValues\", \"operate\", \"edit\"], \"expires\": \"90d\"}.";
        return refuse(StatusCode::BAD_REQUEST, "invalid_request", message);
    };
    if !asked.can.iter().all(|p| caller.may(*p)) {
        let message = "Your key cannot give what it does not have.";
        return refuse(StatusCode::FORBIDDEN, "forbidden", message);
    }
    let now = state.clock.now_ms();
    let own_end = caller.key.as_ref().and_then(|key| key.expires_at_ms);
    let made = ends_at(&asked.expires, now).and_then(|end| {
        // A key never outlives the one that made it, or it would be a way to keep one's own.
        let end = end.into_iter().chain(own_end).min();
        StudioKey::new(&asked.name, &asked.can, end, Some(caller.who.clone()), now)
    });
    let (key, secret) = match made {
        Ok(made) => made,
        Err(err) => return failed(&err),
    };
    match access.add_key(&key, &secret_hash(&secret)).await {
        Ok(()) => {
            let body = json!({ "key": shown(&key, now), "secret": secret });
            (StatusCode::CREATED, Json(body)).into_response()
        }
        Err(err) => failed(&err),
    }
}

async fn cancel(
    State(state): State<StudioState>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
) -> Response {
    let Some(access) = store(&state) else {
        return no_keys();
    };
    let now = state.clock.now_ms();
    match access.cancel_key(&id, Some(&caller.who), now).await {
        Ok(cancelled) => Json(json!({ "id": id, "cancelled": cancelled })).into_response(),
        Err(err) => failed(&err),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Asked {
    key: Option<String>,
    before: Option<String>,
    limit: Option<u32>,
}

async fn audit(State(state): State<StudioState>, asked: Option<Query<Asked>>) -> Response {
    let Some(access) = store(&state) else {
        return no_keys();
    };
    let invalid = || {
        let message =
            "Filter by ?key=, and go on with ?before=<the last answer's next> and ?limit=.";
        refuse(StatusCode::BAD_REQUEST, "invalid_request", message)
    };
    let Some(Query(asked)) = asked else {
        return invalid();
    };
    let before = match asked.before.as_deref().map(place) {
        Some(None) => return invalid(),
        Some(found) => found,
        None => None,
    };
    let limit = asked.limit.unwrap_or(PAGE).clamp(1, PAGE_MAX);
    let search = ActSearch {
        key_id: asked.key,
        before,
        limit,
    };
    match access.acts(&search).await {
        Ok(acts) => {
            let full = u32::try_from(acts.len()).is_ok_and(|n| n == limit);
            let last = acts.last().filter(|_| full);
            let next = last.map(|act| format!("{}.{}", act.at_ms, act.id));
            Json(json!({ "acts": acts, "next": next })).into_response()
        }
        Err(err) => failed(&err),
    }
}

/// `<at>.<id>`, as `next` gives it.
fn place(text: &str) -> Option<(u64, String)> {
    let (at, id) = text.split_once('.')?;
    Some((at.parse().ok()?, id.to_owned()))
}
