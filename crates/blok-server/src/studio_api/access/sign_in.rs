//! `POST /__blok/api/v1/session`: a key becomes a browser session, so no script of a page ever
//! holds the key; `DELETE` ends it.

use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use blok_domain::BlokError;
use blok_engine::studio_access::{StudioAccess, StudioAct, StudioKey, random_hex, secret_hash};
use serde::Deserialize;
use serde_json::json;

use super::{
    SESSION_COOKIE, Unknown, as_http_request, came_from, refuse, session_of, unknown, used,
};
use crate::studio_api::StudioState;

/// A session lasts a working day, and never longer than its key.
const SESSION_MS: u64 = 12 * 3_600_000;
/// Wrong keys an address may send in each window.
const TRIES: u32 = 10;
const WINDOW_MS: u64 = 15 * 60_000;

pub(crate) fn router() -> Router<StudioState> {
    Router::new().route("/__blok/api/v1/session", post(sign_in).delete(sign_out))
}

/// The key of `secret`, or why not. A wrong one counts against `from`, on every replica.
pub(super) async fn key_of(
    access: &dyn StudioAccess,
    secret: &str,
    from: &[(String, u32)],
    now_ms: u64,
) -> Result<StudioKey, Unknown> {
    let window = now_ms - now_ms % WINDOW_MS;
    for (from, share) in from {
        let failures = access.failures(from, window).await;
        if failures.map_err(Unknown::Failed)? >= TRIES * share {
            return Err(Unknown::TooMany(window + WINDOW_MS - now_ms));
        }
    }
    let key = access.key_of(&secret_hash(secret)).await;
    if let Some(key) = key
        .map_err(Unknown::Failed)?
        .filter(|key| key.opens(now_ms))
    {
        used(access, &key, now_ms).await;
        return Ok(key);
    }
    for (from, _) in from {
        let counted = access.add_failure(from, window).await;
        counted.map_err(Unknown::Failed)?;
    }
    Err(Unknown::Stranger)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignIn {
    key: String,
}

async fn sign_in(State(state): State<StudioState>, req: Request) -> Response {
    let Some(access) = super::store(&state) else {
        let message = "This Studio opens without a key.";
        return refuse(StatusCode::CONFLICT, "no_sign_in", message);
    };
    let (from, plain) = (came_from(&req), is_this_machine(req.headers()));
    let body = axum::body::to_bytes(req.into_body(), 4096).await;
    let asked = body
        .ok()
        .and_then(|b| serde_json::from_slice::<SignIn>(&b).ok());
    let Some(SignIn { key: secret }) = asked else {
        let message = "Send {\"key\": \"blok_studio_...\"}.";
        return refuse(StatusCode::BAD_REQUEST, "invalid_request", message);
    };
    let now = state.clock.now_ms();
    let key = match key_of(access.as_ref(), secret.trim(), &from, now).await {
        Ok(key) => key,
        Err(Unknown::Stranger) => {
            let message = "This key opens nothing: it is wrong, expired or cancelled.";
            return refuse(StatusCode::UNAUTHORIZED, "invalid_key", message);
        }
        Err(why) => return unknown(&why),
    };
    match open(access.as_ref(), &key, now).await {
        Ok((session, until)) => {
            let seconds = until.saturating_sub(now) / 1000;
            with_cookie(&session, seconds, plain)
        }
        Err(err) => unknown(&Unknown::Failed(err)),
    }
}

/// A new session of `key`, and until when it lasts; the sign-in goes in the record.
async fn open(
    access: &dyn StudioAccess,
    key: &StudioKey,
    now_ms: u64,
) -> Result<(String, u64), BlokError> {
    let session = random_hex()?;
    let longest = now_ms + SESSION_MS;
    let until = key.expires_at_ms.map_or(longest, |end| end.min(longest));
    let act = StudioAct {
        id: random_hex()?,
        at_ms: now_ms,
        who: key.name.clone(),
        key_id: Some(key.id.clone()),
        action: "POST /__blok/api/v1/session".to_owned(),
        target: "/__blok/api/v1/session".to_owned(),
        status: Some(StatusCode::NO_CONTENT.as_u16()),
    };
    access.begin_act(&act).await?;
    let kept = secret_hash(&session);
    access.add_session(&kept, &key.id, (now_ms, until)).await?;
    Ok((session, until))
}

async fn sign_out(State(state): State<StudioState>, req: Request) -> Response {
    let plain = is_this_machine(req.headers());
    if let (Some(access), Some(session)) =
        (super::store(&state), session_of(&as_http_request(&req)))
        && let Err(err) = access.end_session(&secret_hash(&session)).await
    {
        return unknown(&Unknown::Failed(err));
    }
    with_cookie("", 0, plain)
}

/// `Strict`: a link on another site opens Studio signed out, and no page there can use the session.
fn with_cookie(session: &str, seconds: u64, plain: bool) -> Response {
    let secure = if plain { "" } else { "; Secure" };
    let cookie = format!(
        "{SESSION_COOKIE}={session}; Path=/__blok; Max-Age={seconds}; HttpOnly; SameSite=Strict{secure}"
    );
    (StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response()
}

/// Whether the browser is on this machine (or at the end of an SSH tunnel), where Studio answers in
/// plain HTTP and some browsers refuse a `Secure` cookie.
pub(crate) fn is_this_machine(headers: &HeaderMap) -> bool {
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    let host = host.unwrap_or_default();
    let name = host.strip_prefix('[').map_or_else(
        || host.split(':').next().unwrap_or_default(),
        |v6| v6.split(']').next().unwrap_or_default(),
    );
    matches!(name, "localhost" | "127.0.0.1" | "::1")
}

/// What an answer to `GET /__blok/api/v1` says to who has not signed in.
pub(crate) fn sign_in_first() -> Json<serde_json::Value> {
    Json(json!({ "api": 1, "signIn": true, "signedIn": false }))
}
