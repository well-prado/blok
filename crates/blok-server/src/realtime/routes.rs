//! Axum WebSocket (`/ws/:channel`), SSE (`/sse/:channel`), and HTTP publish/presence routes.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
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

use super::{PresenceGuard, RealtimeEvent, RealtimeHub};

/// Configuration for the mounted `/__blok/realtime/*` router.
#[derive(Clone)]
pub struct RealtimeRouterConfig {
    pub hub: Arc<RealtimeHub>,
    pub authenticator: Option<Arc<dyn Authenticator>>,
    pub require_auth: bool,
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

/// Longest channel name; a room per name lives in memory, so names stay short and plain.
const MAX_CHANNEL_LEN: usize = 128;
/// Largest WebSocket frame read; axum's default (64 MiB) lets one client fill the memory.
const MAX_WS_MESSAGE_BYTES: usize = 64 * 1024;
/// Longest `?name=` kept as an anonymous member's subject and presence name.
const MAX_NAME_LEN: usize = 64;

/// A channel name: 1 to 128 of ASCII letters, digits and `-_.:`.
fn valid_channel(channel: &str) -> bool {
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
fn cross_site() -> Response {
    let message = "A page on another site opened this channel.";
    let body = serde_json::json!({ "error": "cross_origin_request", "message": message });
    (StatusCode::FORBIDDEN, axum::Json(body)).into_response()
}

/// Who is on the other end: the signed-in principal's subject and tenant, or an anonymous name.
#[derive(Debug, Clone)]
struct Caller {
    subject: String,
    tenant: Option<String>,
    signed_in: bool,
    operator: bool,
}

/// Private channels: `user:<subject>[:...]` is that user's alone, `tenant:<id>[:...]` that
/// tenant's members' alone (an operator with `blok:studio` reaches both); any other name is open
/// to every caller the realtime routes let in, as before.
fn may_use(caller: &Caller, channel: &str) -> bool {
    let owner = |prefix: &str| {
        channel
            .strip_prefix(prefix)
            .map(|rest| rest.split(':').next().unwrap_or_default())
    };
    if caller.operator {
        return true;
    }
    if let Some(user) = owner("user:") {
        return caller.signed_in && !user.is_empty() && caller.subject == user;
    }
    if let Some(tenant) = owner("tenant:") {
        return caller.signed_in && !tenant.is_empty() && caller.tenant.as_deref() == Some(tenant);
    }
    true
}

fn not_yours() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({
            "error": "forbidden_channel",
            "message": "A user: or tenant: channel belongs to that user or tenant only.",
        })),
    )
        .into_response()
}

/// [`resolve_caller`], then whether it may use `channel`.
async fn caller_for(
    cfg: &RealtimeRouterConfig,
    headers: &HeaderMap,
    query: &JoinQuery,
    channel: &str,
) -> Result<Caller, Response> {
    let caller = resolve_caller(cfg, headers, query).await?;
    if may_use(&caller, channel) {
        Ok(caller)
    } else {
        Err(not_yours())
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
                    subject: principal.subject,
                    tenant: principal.tenant_id,
                    signed_in: true,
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
        tenant: None,
        signed_in: false,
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
    if !valid_channel(&channel) {
        return bad_channel();
    }
    let subject = match caller_for(&cfg, &headers, &query, &channel).await {
        Ok(caller) => caller.subject,
        Err(resp) => return resp,
    };
    let meta = initial_meta(&query);
    let hub = Arc::clone(&cfg.hub);
    ws.max_message_size(MAX_WS_MESSAGE_BYTES)
        .max_frame_size(MAX_WS_MESSAGE_BYTES)
        .on_upgrade(move |socket| drive_ws(socket, hub, channel, subject, meta))
}

async fn drive_ws(
    mut socket: WebSocket,
    hub: Arc<RealtimeHub>,
    channel: String,
    subject: String,
    meta: Value,
) {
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

    loop {
        tokio::select! {
            recv = rx.recv() => {
                if !forward_broadcast(&mut socket, recv).await {
                    break;
                }
            }
            inbound = socket.recv() => {
                match inbound {
                    Some(Ok(msg)) => {
                        if !handle_ws_message(&mut socket, &hub, &channel, &subject, &guard, msg).await {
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

async fn handle_ws_message(
    socket: &mut WebSocket,
    hub: &RealtimeHub,
    channel: &str,
    subject: &str,
    guard: &PresenceGuard,
    msg: Message,
) -> bool {
    match msg {
        Message::Text(text) => {
            dispatch_text_frame(socket, hub, channel, subject, guard.client_id(), &text).await
        }
        Message::Ping(bytes) => socket.send(Message::Pong(bytes)).await.is_ok(),
        Message::Close(_) => false,
        Message::Binary(_) | Message::Pong(_) => true,
    }
}

async fn dispatch_text_frame(
    socket: &mut WebSocket,
    hub: &RealtimeHub,
    channel: &str,
    subject: &str,
    client_id: &str,
    text: &str,
) -> bool {
    if let Ok(frame) = serde_json::from_str::<InboundWsFrame>(text) {
        match frame {
            InboundWsFrame::Presence { meta } => {
                hub.update_presence(channel, client_id, meta);
            }
            InboundWsFrame::Publish { event, payload } => {
                hub.publish(
                    channel,
                    event,
                    subject.to_owned(),
                    Some(client_id.to_owned()),
                    payload,
                );
            }
            InboundWsFrame::Ping => {
                let pong = json!({ "event": "pong" }).to_string();
                return socket.send(Message::Text(pong)).await.is_ok();
            }
        }
    } else {
        let payload =
            serde_json::from_str::<Value>(text).unwrap_or_else(|_| Value::String(text.to_owned()));
        hub.publish(
            channel,
            "message",
            subject.to_owned(),
            Some(client_id.to_owned()),
            payload,
        );
    }
    true
}

async fn sse_handler(
    Path(channel): Path<String>,
    Query(query): Query<JoinQuery>,
    headers: HeaderMap,
    State(cfg): State<Arc<RealtimeRouterConfig>>,
) -> Response {
    if !valid_channel(&channel) {
        return bad_channel();
    }
    let subject = match caller_for(&cfg, &headers, &query, &channel).await {
        Ok(caller) => caller.subject,
        Err(resp) => return resp,
    };
    let meta = initial_meta(&query);
    let (member, roster, rx, guard) = cfg.hub.join(&channel, subject, meta);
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
    let live = stream::unfold((rx, guard), |(mut rx, guard)| async move {
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    let data = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_owned());
                    let item = Event::default().event(ev.event).data(data);
                    return Some((Ok::<Event, Infallible>(item), (rx, guard)));
                }
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return None,
            }
        }
    });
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
    if !valid_channel(&channel) {
        return bad_channel();
    }
    let subject = match caller_for(&cfg, &headers, &query, &channel).await {
        Ok(caller) => caller.subject,
        Err(resp) => return resp,
    };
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
    if let Err(resp) = caller_for(&cfg, &headers, &query, &channel).await {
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
    let mut channels = cfg.hub.channels();
    channels.retain(|c| may_use(&caller, &c.channel));
    Json(json!({ "channels": channels })).into_response()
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
