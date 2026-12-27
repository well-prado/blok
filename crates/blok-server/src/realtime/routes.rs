//! Axum WebSocket (`/ws/:channel`), SSE (`/sse/:channel`), and HTTP publish/presence routes.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use blok_http::{Authenticator, HeaderValue as BlokHeaderValue, HttpRequest};
use futures::stream;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use super::access::{Access, Caller, ChannelRules, Unavailable};
use super::live::closed;
use super::session::Session;
use super::{RealtimeEvent, RealtimeHub};

/// Configuration for the mounted `/__blok/realtime/*` router.
#[derive(Clone)]
pub struct RealtimeRouterConfig {
    pub hub: Arc<RealtimeHub>,
    pub authenticator: Option<Arc<dyn Authenticator>>,
    pub require_auth: bool,
    /// Who may use which channel (blok.json `realtime.authorize`).
    pub rules: ChannelRules,
}

impl std::fmt::Debug for RealtimeRouterConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RealtimeRouterConfig")
            .field("require_auth", &self.require_auth)
            .field("has_authenticator", &self.authenticator.is_some())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Default, Deserialize)]
struct JoinQuery {
    token: Option<String>,
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PublishBody {
    #[serde(default = "default_event")]
    event: String,
    #[serde(default)]
    payload: Value,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum InboundWsFrame {
    Presence {
        #[serde(default)]
        meta: Value,
    },
    Publish {
        #[serde(default = "default_event")]
        event: String,
        #[serde(default)]
        payload: Value,
    },
    Ping,
}

fn default_event() -> String {
    "message".to_owned()
}

/// Longest name of an event.
const MAX_EVENT_LEN: usize = 128;

/// Why a name cannot be an event's, if so. SSE writes it on one line of its own.
fn bad_event(name: &str) -> Option<&'static str> {
    let bad = name.is_empty() || name.len() > MAX_EVENT_LEN || name.chars().any(char::is_control);
    bad.then_some("An event's name has 1 to 128 bytes and no line breaks or control characters.")
}

/// Longest channel name; a room per name lives in memory, so names stay short and plain.
const MAX_CHANNEL_LEN: usize = 128;
/// Largest WebSocket frame read; axum's default (64 MiB) lets one client fill the memory.
pub(super) const MAX_WS_MESSAGE_BYTES: usize = 64 * 1024;
/// Longest `?name=` kept as an anonymous member's subject and presence name.
const MAX_NAME_LEN: usize = 64;

/// A channel name: 1 to 128 of ASCII letters, digits and `-_.:`.
pub(super) fn valid_channel(channel: &str) -> bool {
    !channel.is_empty()
        && channel.len() <= MAX_CHANNEL_LEN
        && channel
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn bad_channel() -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "error": "invalid_channel",
            "message": "A channel name is 1 to 128 letters, digits, '-', '_', '.' or ':'.",
        })),
    )
        .into_response()
}

/// Mounts native WebSocket, SSE, HTTP publish, and presence endpoints under `/__blok/realtime/*`.
pub fn realtime_router(cfg: RealtimeRouterConfig) -> Router {
    Router::new()
        .route("/__blok/realtime/ws/:channel", get(ws_handler))
        .route("/__blok/realtime/sse/:channel", get(sse_handler))
        .route("/__blok/realtime/publish/:channel", post(publish_handler))
        .route("/__blok/realtime/presence/:channel", get(presence_handler))
        .route("/__blok/realtime/channels", get(channels_handler))
        .with_state(Arc::new(cfg))
}

/// A page on another site opened this with the browser's cookie (cross-site WebSocket hijacking).
pub(super) fn cross_site() -> Response {
    let message = "A page on another site opened this channel.";
    let body = serde_json::json!({ "error": "cross_origin_request", "message": message });
    (StatusCode::FORBIDDEN, axum::Json(body)).into_response()
}

fn forbidden(message: &str) -> Response {
    let body = json!({ "error": "forbidden_channel", "message": message });
    (StatusCode::FORBIDDEN, Json(body)).into_response()
}

/// The app's channel rule did not answer: nobody gets in on a guess.
fn rule_unavailable() -> Response {
    let message = "The channel's access could not be checked. Try again.";
    let body = json!({ "error": "authorization_unavailable", "message": message });
    (StatusCode::SERVICE_UNAVAILABLE, Json(body)).into_response()
}

/// [`resolve_caller`], then what it may do in `channel`.
async fn caller_for(
    cfg: &RealtimeRouterConfig,
    headers: &HeaderMap,
    query: &JoinQuery,
    channel: &str,
) -> Result<(Caller, Access), Response> {
    if !valid_channel(channel) {
        return Err(bad_channel());
    }
    let caller = resolve_caller(cfg, headers, query).await?;
    match cfg.rules.access(&caller, channel).await {
        Ok(access) => Ok((caller, access)),
        Err(Unavailable) => Err(rule_unavailable()),
    }
}

/// [`caller_for`] one that may read `channel`.
async fn reader_of(
    cfg: &RealtimeRouterConfig,
    headers: &HeaderMap,
    query: &JoinQuery,
    channel: &str,
) -> Result<(Caller, Access), Response> {
    let (caller, access) = caller_for(cfg, headers, query, channel).await?;
    if access.read {
        Ok((caller, access))
    } else {
        Err(forbidden("This channel is not open to you."))
    }
}

async fn resolve_caller(
    cfg: &RealtimeRouterConfig,
    headers: &HeaderMap,
    query: &JoinQuery,
) -> Result<Caller, Response> {
    let mut map = BTreeMap::new();
    for (k, v) in headers {
        if let Ok(s) = v.to_str() {
            map.insert(
                k.as_str().to_ascii_lowercase(),
                BlokHeaderValue::Single(s.to_owned()),
            );
        }
    }
    if !map.contains_key("authorization")
        && let Some(tok) = query.token.as_deref()
        && !tok.trim().is_empty()
    {
        map.insert(
            "authorization".to_owned(),
            BlokHeaderValue::Single(format!("Bearer {tok}")),
        );
    }

    let http_req = HttpRequest {
        method: "GET".to_owned(),
        headers: map,
        ..HttpRequest::default()
    };
    if blok_http::cross_site_cookie_use(&http_req) {
        return Err(cross_site());
    }

    if let Some(auth) = &cfg.authenticator {
        match auth.authenticate(&http_req).await {
            Some(principal) => {
                let operator =
                    principal.has_all_scopes(&[crate::studio_api::STUDIO_SCOPE.to_owned()]);
                return Ok(Caller {
                    subject: principal.subject.clone(),
                    principal: Some(principal),
                    operator,
                });
            }
            None if cfg.require_auth => return Err(unauthorized()),
            None => {}
        }
    } else if cfg.require_auth {
        return Err(unauthorized());
    }
    Ok(Caller {
        subject: short_name(query).unwrap_or_else(|| "anonymous".to_owned()),
        principal: None,
        operator: false,
    })
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "error": "unauthenticated", "message": "Valid bearer token required for realtime." })),
    )
        .into_response()
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    Path(channel): Path<String>,
    Query(query): Query<JoinQuery>,
    headers: HeaderMap,
    State(cfg): State<Arc<RealtimeRouterConfig>>,
) -> Response {
    let (caller, access) = match reader_of(&cfg, &headers, &query, &channel).await {
        Ok(found) => found,
        Err(resp) => return resp,
    };
    let meta = initial_meta(&query);
    let hub = Arc::clone(&cfg.hub);
    let session = Session::new(&hub, cfg.authenticator.as_ref(), caller.principal);
    let subject = caller.subject;
    ws.max_message_size(MAX_WS_MESSAGE_BYTES)
        .max_frame_size(MAX_WS_MESSAGE_BYTES)
        .on_upgrade(move |socket| drive_ws(socket, hub, session, channel, subject, access, meta))
}

async fn drive_ws(
    mut socket: WebSocket,
    hub: Arc<RealtimeHub>,
    mut session: Session,
    channel: String,
    subject: String,
    access: Access,
    meta: Value,
) {
    // An open socket would not live through a freeze.
    let _work = blok_engine::freeze().work();
    let (member, roster, mut rx, guard) = hub.join(&channel, subject.clone(), meta);
    let sync = json!({
        "channel": channel,
        "event": "presence.sync",
        "self": member,
        "members": roster,
    });
    if let Ok(text) = serde_json::to_string(&sync)
        && socket.send(Message::Text(text)).await.is_err()
    {
        return;
    }
    let room = Seat {
        hub,
        channel,
        subject,
        client_id: guard.client_id().to_owned(),
        access,
    };

    let mut closing = room.hub.closing();
    loop {
        tokio::select! {
            () = closed(&mut closing) => {
                let _ = socket.send(Message::Close(None)).await;
                break;
            }
            () = session.ended() => {
                let _ = socket.send(Message::Close(Some(signed_out()))).await;
                break;
            }
            recv = rx.recv() => {
                if !forward_broadcast(&mut socket, recv).await {
                    break;
                }
            }
            inbound = socket.recv() => {
                match inbound {
                    Some(Ok(msg)) => {
                        if !handle_ws_message(&mut socket, &room, msg).await {
                            break;
                        }
                    }
                    Some(Err(_)) | None => break,
                }
            }
        }
    }
    // The receiver goes first: a room is pruned on leave only when nobody listens to it any more.
    drop(rx);
    drop(guard);
}

/// Tells a client that connecting again needs another sign-in.
fn signed_out() -> CloseFrame<'static> {
    CloseFrame {
        code: close_code::POLICY,
        reason: "session_revoked".into(),
    }
}

async fn forward_broadcast(socket: &mut WebSocket, recv: Result<RealtimeEvent, RecvError>) -> bool {
    match recv {
        Ok(ev) => match serde_json::to_string(&ev) {
            Ok(text) => socket.send(Message::Text(text)).await.is_ok(),
            Err(_) => true,
        },
        Err(RecvError::Lagged(_)) => true,
        Err(RecvError::Closed) => false,
    }
}

/// A connected member's room and what it may do there.
struct Seat {
    hub: Arc<RealtimeHub>,
    channel: String,
    subject: String,
    client_id: String,
    access: Access,
}

impl Seat {
    fn publish(&self, event: String, payload: Value) {
        let from = Some(self.client_id.clone());
        self.hub
            .publish(&self.channel, event, self.subject.clone(), from, payload);
    }
}

async fn handle_ws_message(socket: &mut WebSocket, room: &Seat, msg: Message) -> bool {
    match msg {
        Message::Text(text) => dispatch_text_frame(socket, room, &text).await,
        Message::Ping(bytes) => socket.send(Message::Pong(bytes)).await.is_ok(),
        Message::Close(_) => false,
        Message::Binary(_) | Message::Pong(_) => true,
    }
}

/// Any text that is not a frame of ours is published as a `message`.
fn inbound_frame(text: &str) -> InboundWsFrame {
    serde_json::from_str(text).unwrap_or_else(|_| InboundWsFrame::Publish {
        event: default_event(),
        payload: serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned())),
    })
}

async fn dispatch_text_frame(socket: &mut WebSocket, room: &Seat, text: &str) -> bool {
    let answer = match inbound_frame(text) {
        InboundWsFrame::Presence { meta } => {
            room.hub
                .update_presence(&room.channel, &room.client_id, meta);
            return true;
        }
        InboundWsFrame::Publish { event, payload } if room.access.write => {
            let Some(why) = bad_event(&event) else {
                room.publish(event, payload);
                return true;
            };
            json!({ "event": "error", "error": "invalid_event", "message": why })
        }
        InboundWsFrame::Publish { .. } => json!({
            "event": "error",
            "error": "forbidden_channel",
            "message": "You may not publish to this channel.",
        }),
        InboundWsFrame::Ping => json!({ "event": "pong" }),
    };
    socket.send(Message::Text(answer.to_string())).await.is_ok()
}

/// Another replica may be older and pass on a name with a line break, on which `Event` panics.
fn sse_event(ev: &RealtimeEvent) -> Event {
    let data = serde_json::to_string(ev).unwrap_or_else(|_| "{}".to_owned());
    let name = ev.event.replace(['\r', '\n'], " ");
    Event::default().event(name).data(data)
}

async fn sse_handler(
    Path(channel): Path<String>,
    Query(query): Query<JoinQuery>,
    headers: HeaderMap,
    State(cfg): State<Arc<RealtimeRouterConfig>>,
) -> Response {
    let caller = match reader_of(&cfg, &headers, &query, &channel).await {
        Ok((caller, _)) => caller,
        Err(resp) => return resp,
    };
    let meta = initial_meta(&query);
    let (member, roster, rx, guard) = cfg.hub.join(&channel, caller.subject, meta);
    let sync_payload = json!({
        "channel": channel,
        "event": "presence.sync",
        "self": member,
        "members": roster,
    });
    let initial = stream::once(async move {
        Ok::<Event, Infallible>(
            Event::default()
                .event("presence.sync")
                .data(sync_payload.to_string()),
        )
    });
    let closing = cfg.hub.closing();
    let session = Session::new(&cfg.hub, cfg.authenticator.as_ref(), caller.principal);
    let live = stream::unfold(
        (rx, guard, closing, session),
        |(mut rx, guard, mut closing, mut session)| async move {
            loop {
                let heard = tokio::select! {
                    () = closed(&mut closing) => return None,
                    () = session.ended() => return None,
                    heard = rx.recv() => heard,
                };
                match heard {
                    Ok(ev) => {
                        return Some((
                            Ok::<Event, Infallible>(sse_event(&ev)),
                            (rx, guard, closing, session),
                        ));
                    }
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => return None,
                }
            }
        },
    );
    let combined = futures::StreamExt::chain(initial, live);
    Sse::new(combined)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("ping"),
        )
        .into_response()
}

async fn publish_handler(
    Path(channel): Path<String>,
    Query(query): Query<JoinQuery>,
    headers: HeaderMap,
    State(cfg): State<Arc<RealtimeRouterConfig>>,
    Json(body): Json<PublishBody>,
) -> Response {
    let subject = match caller_for(&cfg, &headers, &query, &channel).await {
        Ok((caller, access)) if access.write => caller.subject,
        Ok(_) => return forbidden("You may not publish to this channel."),
        Err(resp) => return resp,
    };
    if let Some(why) = bad_event(&body.event) {
        let body = json!({ "error": "invalid_event", "message": why });
        return (StatusCode::BAD_REQUEST, Json(body)).into_response();
    }
    let delivered = cfg
        .hub
        .publish(&channel, body.event, subject, None, body.payload);
    (
        StatusCode::ACCEPTED,
        Json(json!({ "channel": channel, "delivered": delivered })),
    )
        .into_response()
}

async fn presence_handler(
    Path(channel): Path<String>,
    Query(query): Query<JoinQuery>,
    headers: HeaderMap,
    State(cfg): State<Arc<RealtimeRouterConfig>>,
) -> Response {
    if let Err(resp) = reader_of(&cfg, &headers, &query, &channel).await {
        return resp;
    }
    let members = cfg.hub.presence(&channel);
    Json(json!({ "channel": channel, "count": members.len(), "members": members })).into_response()
}

async fn channels_handler(
    Query(query): Query<JoinQuery>,
    headers: HeaderMap,
    State(cfg): State<Arc<RealtimeRouterConfig>>,
) -> Response {
    let caller = match resolve_caller(&cfg, &headers, &query).await {
        Ok(caller) => caller,
        Err(resp) => return resp,
    };
    match cfg.rules.readable(&caller, cfg.hub.channels()).await {
        Ok(channels) => Json(json!({ "channels": channels })).into_response(),
        Err(Unavailable) => rule_unavailable(),
    }
}

fn initial_meta(query: &JoinQuery) -> Value {
    match short_name(query) {
        Some(name) => json!({ "name": name }),
        None => json!({}),
    }
}

/// The `?name=` a caller gave, cut to [`MAX_NAME_LEN`] characters; none when blank.
fn short_name(query: &JoinQuery) -> Option<String> {
    let name = query.name.as_deref()?.trim();
    (!name.is_empty()).then(|| name.chars().take(MAX_NAME_LEN).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_event_another_replica_named_with_a_line_break_does_not_stop_the_stream() {
        let _ = sse_event(&RealtimeEvent {
            channel: "orders".to_owned(),
            event: "a\r\nb".to_owned(),
            sender: "ana".to_owned(),
            client_id: None,
            ts_ms: 1,
            payload: Value::Null,
        });
    }
}
