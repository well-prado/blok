//! Who may call the Studio's API on a server (BLOK-454): a key (`blok_studio_..`) with the
//! permissions it was given, sent as a bearer token or behind a browser session, or a token with
//! the scope `blok:studio`, which reaches what it always did. Each action is recorded.

mod data;
mod routes;
pub(crate) mod sign_in;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Json;
use axum::extract::{ConnectInfo, MatchedPath, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use blok_domain::{BlokError, Principal};
use blok_engine::studio_access::{
    Permission, STUDIO_KEY_PREFIX, StudioAccess, StudioAct, StudioKey, random_hex, secret_hash,
};
use blok_http::{HeaderValue, HttpRequest};
use serde_json::{Value, json};

pub(crate) use self::routes::{Again, rule};
use self::routes::{Need, Rule};
use super::{STUDIO_SCOPE, StudioState};

pub(crate) use self::data::without_data;

/// The cookie of a browser session: an id of its own, never the key.
pub(crate) const SESSION_COOKIE: &str = "blok_studio_session";

/// Who calls, and what they may do.
#[derive(Debug, Clone)]
pub(crate) struct Caller {
    pub who: String,
    pub can: Vec<Permission>,
    /// `None`: a token with the scope `blok:studio`, or a session of a panel's ticket.
    pub key: Option<StudioKey>,
    /// Until when, for a session of a panel's ticket.
    pub until_ms: Option<u64>,
}

impl Caller {
    fn of_key(key: StudioKey) -> Self {
        Self {
            who: key.name.clone(),
            can: key.can.clone(),
            until_ms: key.expires_at_ms,
            key: Some(key),
        }
    }

    /// Today's reach of the old scope: everything but the keys, which would outlive the token, and
    /// the rows of the app's tables, which only a key that says so opens.
    fn of_token(principal: &Principal) -> Self {
        Self {
            who: principal.subject.clone(),
            can: Permission::KEEPER.to_vec(),
            key: None,
            until_ms: None,
        }
    }

    pub(crate) fn may(&self, permission: Permission) -> bool {
        self.can.contains(&permission)
    }

    /// Whether it may manage keys. The one thing it may lack, to see the tables, it cannot give
    /// either, so nobody makes a key that can do more than their own.
    pub(crate) fn keeps_keys(&self) -> bool {
        self.key.is_some() && Permission::KEEPER.iter().all(|p| self.may(*p))
    }

    fn meets(&self, need: Need) -> bool {
        match need {
            Need::Anyone => true,
            Need::All(needs) => needs.iter().all(|p| self.may(*p)),
            Need::SeeWithoutData => self.may(Permission::See),
            Need::Keys => self.keeps_keys(),
        }
    }
}

/// Why a caller is not known.
enum Unknown {
    /// It sent nothing, or something that opens nothing.
    Stranger,
    /// It is known, and Studio is not for it.
    NoScope,
    /// Too many wrong keys from there; how long until it may try again.
    TooMany(u64),
    /// The database did not answer.
    Failed(BlokError),
}

/// Middleware of every route of the Studio's API under `serve`.
pub(crate) async fn guard(
    State(state): State<StudioState>,
    mut req: Request,
    next: Next,
) -> Response {
    let http = as_http_request(&req);
    if blok_http::cross_site_cookie_write(&http) {
        let message = "A page on another site sent this request.";
        return refuse(StatusCode::FORBIDDEN, "cross_origin_request", message);
    }
    let matched = req.extensions().get::<MatchedPath>();
    let path = matched.map(|m| m.as_str().to_owned()).unwrap_or_default();
    let Some(rule) = rule(req.method().as_str(), &path) else {
        let message = "No permission opens this route.";
        return refuse(StatusCode::FORBIDDEN, "forbidden", message);
    };
    let caller = if state.tickets_from.is_some() {
        // The app's keys and tokens are of the app's own Studio; here only the gate lets in.
        let given = req.extensions().get::<Caller>().cloned();
        given.ok_or(Unknown::Stranger)
    } else {
        caller(&state, &came_from(&req), &http).await
    };
    let caller = match caller {
        Ok(caller) => Some(caller),
        Err(_) if rule.need == Need::Anyone => None,
        Err(why) => return unknown(&why),
    };
    let Some(caller) = caller else {
        return next.run(req).await;
    };
    if !caller.meets(rule.need) {
        return forbidden(rule);
    }
    // Handlers that record who acted (abandon, cancel, pause) read it.
    if req.extensions().get::<Principal>().is_none() {
        req.extensions_mut().insert(principal_of(&caller));
    }
    let hides = !caller.may(Permission::SeeValues);
    req.extensions_mut().insert(caller.clone());
    let answer = if rule.acts {
        recorded(&state, &caller, rule, req, next).await
    } else {
        next.run(req).await
    };
    if hides && answer.status().is_success() && (rule.acts || rule.need == Need::SeeWithoutData) {
        return hide(answer).await;
    }
    answer
}

/// A stream hides by itself, event by event; only a JSON answer is read back here.
async fn hide(answer: Response) -> Response {
    let kind = answer.headers().get(header::CONTENT_TYPE);
    let kind = kind.and_then(|v| v.to_str().ok()).unwrap_or_default();
    if !kind.starts_with("application/json") {
        return answer;
    }
    data::hidden(answer).await.unwrap_or_else(|| {
        let message = "The answer could not be shown without its data.";
        refuse(StatusCode::INTERNAL_SERVER_ERROR, "not_hidden", message)
    })
}

/// Writes the action down before it is done, and its answer after. An action that cannot be
/// written down is not done.
async fn recorded(
    state: &StudioState,
    caller: &Caller,
    rule: &Rule,
    req: Request,
    next: Next,
) -> Response {
    let target = req.uri().path().to_owned();
    let act = match written(state, caller, rule, target).await {
        Ok(Some(act)) => act,
        Ok(None) => return next.run(req).await,
        Err(refused) => return refused,
    };
    let (answer, ended) = match (&state.apart, rule.in_app) {
        (Some(apart), Some(again)) => apart.ask_the_app(&act, again, req).await,
        _ => (next.run(req).await, true),
    };
    if !ended {
        return answer;
    }
    ended_with(state, &act, answer.status()).await;
    answer
}

/// Writes down what `caller` is about to do. `None` where nothing is recorded: under `dev`.
async fn written(
    state: &StudioState,
    caller: &Caller,
    rule: &Rule,
    target: String,
) -> Result<Option<StudioAct>, Response> {
    let Some(access) = &state.access else {
        return Ok(None);
    };
    let failed = |err| unknown(&Unknown::Failed(err));
    let act = StudioAct {
        id: random_hex().map_err(failed)?,
        at_ms: state.clock.now_ms(),
        who: caller.who.clone(),
        key_id: caller.key.as_ref().map(|key| key.id.clone()),
        action: format!("{} {}", rule.method, rule.path),
        target,
        status: None,
    };
    access.begin_act(&act).await.map_err(failed)?;
    Ok(Some(act))
}

async fn ended_with(state: &StudioState, act: &StudioAct, status: StatusCode) {
    let Some(access) = &state.access else {
        return;
    };
    // Without it the record says that nobody knows how it ended, which is so.
    if let Err(err) = access.end_act(&act.id, status.as_u16()).await {
        eprintln!(
            "[blok-studio] an action's answer was not recorded: {}",
            err.message
        );
    }
}

/// Does `work`, which its route records by itself because the record says more than the path:
/// what it looked for. It is written down before, as [`recorded`] does.
pub(crate) async fn recorded_as(
    state: &StudioState,
    caller: Option<&Caller>,
    (method, path): (&str, &str),
    target: String,
    work: impl Future<Output = Response>,
) -> Response {
    let (Some(caller), Some(rule)) = (caller, rule(method, path)) else {
        return work.await;
    };
    let act = match written(state, caller, rule, target).await {
        Ok(act) => act,
        Err(refused) => return refused,
    };
    let answer = work.await;
    if let Some(act) = &act {
        ended_with(state, act, answer.status()).await;
    }
    answer
}

async fn caller(
    state: &StudioState,
    from: &[(String, u32)],
    http: &HttpRequest,
) -> Result<Caller, Unknown> {
    let now = state.clock.now_ms();
    if let Some(access) = &state.access {
        if let Some(secret) = bearer(http).filter(|t| t.starts_with(STUDIO_KEY_PREFIX)) {
            let key = sign_in::key_of(access.as_ref(), secret, from, now).await?;
            return Ok(Caller::of_key(key));
        }
        if let Some(session) = session_of(http) {
            let hash = secret_hash(&session);
            let key = access.key_of_session(&hash, now).await;
            let key = key.map_err(Unknown::Failed)?;
            if let Some(key) = key.filter(|key| key.opens(now)) {
                used(access.as_ref(), &key, now).await;
                return Ok(Caller::of_key(key));
            }
        }
    }
    let Some(auth) = &state.authenticator else {
        return Err(Unknown::Stranger);
    };
    let principal = auth.authenticate(http).await.ok_or(Unknown::Stranger)?;
    if principal.has_all_scopes(&[STUDIO_SCOPE.to_owned()]) {
        Ok(Caller::of_token(&principal))
    } else {
        Err(Unknown::NoScope)
    }
}

/// Notes that a key is in use; its request does not wait on a database that fails to.
pub(crate) async fn used(access: &dyn StudioAccess, key: &StudioKey, now_ms: u64) {
    const EVERY_MS: u64 = 60_000;
    let last = key.last_used_at_ms.unwrap_or(0);
    if now_ms.saturating_sub(last) >= EVERY_MS
        && let Err(err) = access.key_used(&key.id, now_ms).await
    {
        eprintln!(
            "[blok-studio] a key's last use was not noted: {}",
            err.message
        );
    }
}

pub(crate) fn principal_of(caller: &Caller) -> Principal {
    Principal {
        subject: caller.who.clone(),
        tenant_id: None,
        roles: Vec::new(),
        scopes: Vec::new(),
        claims: BTreeMap::new(),
    }
}

fn bearer(http: &HttpRequest) -> Option<&str> {
    let sent = http.headers.get("authorization")?.first()?;
    let (scheme, token) = sent.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

pub(crate) fn session_of(http: &HttpRequest) -> Option<String> {
    let cookies = blok_http::parse_cookie_header(http.headers.get("cookie")?.first()?);
    cookies.get(SESSION_COOKIE).cloned()
}

/// How many callers may share the proxy in front, for the wrong keys that count against it.
const SHARE_A_PROXY: u32 = 20;

/// Who the wrong keys of a request count against, and how many times the usual each may send. The
/// last hop alone is not enough behind a network such as Cloudflare: it is an address of theirs that
/// many people come through, and one of them would lock the others out. The hop before it tells
/// them apart, but whoever reaches us without that network writes it as they like, so the last one
/// has a limit too, a wider one.
pub(crate) fn came_from(req: &Request) -> Vec<(String, u32)> {
    let peer = req.extensions().get::<ConnectInfo<SocketAddr>>();
    let peer = peer.map(|ConnectInfo(addr)| addr.ip());
    let lines = req.headers().get_all("x-forwarded-for").iter();
    let forwarded = blok_http::join_forwarded_for(lines.filter_map(|v| v.to_str().ok()));
    let last = blok_http::client_ip(peer, forwarded.as_deref());
    let last = last.unwrap_or_else(|| "unknown".to_owned());
    let before = forwarded.as_deref().and_then(|list| list.rsplit_once(','));
    let before = before.and_then(|(before, _)| blok_http::client_ip(None, Some(before)));
    // A caller that reached us with no proxy wrote the whole list.
    let is_proxied = peer.is_none_or(|peer| last != blok_http::rate_limit_key(peer));
    match before.filter(|before| is_proxied && *before != last) {
        Some(before) => vec![(format!("{before} {last}"), 1), (last, SHARE_A_PROXY)],
        None => vec![(last, 1)],
    }
}

pub(crate) fn as_http_request(req: &Request) -> HttpRequest {
    let mut headers = BTreeMap::new();
    for (name, value) in req.headers() {
        if let Ok(text) = value.to_str() {
            let name = name.as_str().to_ascii_lowercase();
            headers.insert(name, HeaderValue::Single(text.to_owned()));
        }
    }
    HttpRequest {
        method: req.method().as_str().to_owned(),
        headers,
        ..HttpRequest::default()
    }
}

fn forbidden(rule: &Rule) -> Response {
    let needs: Value = match rule.need {
        Need::Keys => json!(["keys"]),
        Need::All(needs) => json!(needs),
        Need::Anyone | Need::SeeWithoutData => json!([Permission::See]),
    };
    let message =
        "Your key does not give this permission. Ask who manages the keys for one that does.";
    let body = json!({ "error": "forbidden", "message": message, "needs": needs });
    (StatusCode::FORBIDDEN, Json(body)).into_response()
}

fn unknown(why: &Unknown) -> Response {
    match why {
        Unknown::Stranger => {
            let message = format!(
                "Studio needs a key ({STUDIO_KEY_PREFIX}..) or a token with the scope \"{STUDIO_SCOPE}\"."
            );
            refuse(StatusCode::UNAUTHORIZED, "unauthenticated", &message)
        }
        Unknown::NoScope => {
            let message = format!("Studio needs a token with the scope \"{STUDIO_SCOPE}\".");
            refuse(StatusCode::FORBIDDEN, "forbidden", &message)
        }
        Unknown::TooMany(wait_ms) => {
            let seconds = wait_ms.div_ceil(1000).max(1);
            let message = "Too many wrong keys from this address. Try again later.";
            let mut answer = refuse(StatusCode::TOO_MANY_REQUESTS, "rate_limited", message);
            answer
                .headers_mut()
                .insert(header::RETRY_AFTER, seconds.into());
            answer
        }
        Unknown::Failed(err) => {
            eprintln!("[blok-studio] a request was not let in: {}", err.message);
            let message = "Studio could not reach its database. Nothing was done.";
            refuse(
                StatusCode::SERVICE_UNAVAILABLE,
                "access_unavailable",
                message,
            )
        }
    }
}

pub(crate) fn refuse(status: StatusCode, error: &str, message: &str) -> Response {
    (status, Json(json!({ "error": error, "message": message }))).into_response()
}

/// The store, for the routes that only a server with keys has.
pub(crate) fn store(state: &StudioState) -> Option<&Arc<dyn StudioAccess>> {
    state.access.as_ref().filter(|_| state.require_auth)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests;
