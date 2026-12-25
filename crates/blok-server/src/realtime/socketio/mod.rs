//! Socket.IO for the clients that speak nothing else (ADR 0066): blok.json `realtime.socketio`
//! names the namespaces, the node that lets a client into each and the nodes that answer its
//! events. A node says which channels the client listens to; what `realtime/publish@1` or
//! `ctx.kv.publish` sends there reaches it as an event. WebSocket only, text only.

mod gone;
mod packet;
mod rooms;
mod socket;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use blok_domain::{BlokError, ErrorCategory};
use blok_engine::Engine;
use blok_http::{HeaderValue as BlokHeaderValue, HttpRequest};
use blok_triggers::caller_addr;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::RealtimeHub;
use super::routes::{MAX_WS_MESSAGE_BYTES, cross_site};

/// blok.json `realtime.socketio`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SocketIoConfig {
    /// Where the client connects: its `path` option.
    #[serde(default = "default_path")]
    pub path: String,
    pub namespaces: BTreeMap<String, SocketNamespace>,
}

/// One namespace: `io("https://app.example.com/dev-worker")` is `/dev-worker`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SocketNamespace {
    /// The node that lets a client in: `{ namespace, headers, auth }` to
    /// `{ session?, join?, expiresAt? }`.
    pub connect: ConnectNode,
    /// The node also gets `ip`, the caller's address.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ip: bool,
    /// The request headers the node gets.
    #[serde(default = "default_headers")]
    pub headers: Vec<String>,
    /// The parameters of the client's `query` option the node gets, as `query`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub query: Vec<String>,
    /// How the channels its clients may listen to begin; the app keeps those for itself.
    pub channels: Vec<String>,
    /// How many channels one connection may listen to here.
    #[serde(default = "default_max_channels")]
    pub max_channels: usize,
    /// The node that answers each event: `{ namespace, event, args, session }` to
    /// `{ join?, leave?, ack? }`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub on: BTreeMap<String, String>,
    /// The node told that a client left (BLOK-373): `{ namespace, session, others }`, `others`
    /// being how many connections with the same session are still open. It may write, and may be
    /// told twice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disconnect: Option<ConnectNode>,
}

/// The node of `connect`: its id, or `{ "node", "connect" }` when it reads a secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ConnectNode {
    Node(String),
    Bound(BoundNode),
}

/// A node and its connections, bound as a step's `connect` binds them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundNode {
    pub node: String,
    #[serde(default)]
    pub connect: BTreeMap<String, String>,
}

impl ConnectNode {
    pub fn id(&self) -> &str {
        match self {
            Self::Node(node) | Self::Bound(BoundNode { node, .. }) => node,
        }
    }

    pub fn connections(&self) -> BTreeMap<String, String> {
        match self {
            Self::Node(_) => BTreeMap::new(),
            Self::Bound(bound) => bound.connect.clone(),
        }
    }
}

/// Paths the host answers itself.
const HOST_PATHS: [&str; 5] = ["/health", "/ready", "/mcp", "/metrics", "/openapi.json"];

fn default_path() -> String {
    "/socket.io/".to_owned()
}

const fn default_max_channels() -> usize {
    1000
}

fn default_headers() -> Vec<String> {
    vec!["authorization".to_owned()]
}

impl SocketIoConfig {
    /// What is wrong with it, before its nodes are looked at.
    pub fn problems(&self) -> Vec<String> {
        let mut found = Vec::new();
        let plain = |c: char| c.is_ascii_alphanumeric() || "/-_.".contains(c);
        let bare = self.bare_path();
        if !bare.starts_with('/') || !bare.chars().all(plain) {
            let path = &self.path;
            found.push(format!(
                "path \"{path}\" is not a path like \"/socket.io/\""
            ));
        } else if HOST_PATHS.contains(&bare) || bare.starts_with("/__blok") {
            found.push(format!("path \"{bare}\" is the host's own"));
        }
        for (name, namespace) in &self.namespaces {
            if !name.starts_with('/') || name.contains([',', '?']) {
                found.push(format!(
                    "namespace \"{name}\" must begin with \"/\" and hold no \",\" or \"?\""
                ));
            }
            if namespace.channels.iter().any(String::is_empty) {
                found.push(format!(
                    "namespace \"{name}\": \"channels\" lists how a channel begins, never \"\""
                ));
            }
        }
        found
    }

    /// The path without its last slash: the client calls either.
    fn bare_path(&self) -> &str {
        self.path.trim_end_matches('/')
    }

    /// Whether an app route written `route` is the endpoint's own.
    pub(crate) fn takes_route(&self, route: &str) -> bool {
        route.trim_end_matches('/') == self.bare_path()
    }

    /// The channels its clients listen to, as a live route names its own (`run:${}`).
    pub(crate) fn channels(&self) -> impl Iterator<Item = String> + '_ {
        let listed = self.namespaces.values().flat_map(|n| &n.channels);
        listed.map(|prefix| format!("{prefix}${{}}"))
    }
}

/// How often a connection is asked whether it is there, and how long it has to answer.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Beat {
    pub every: Duration,
    pub answer: Duration,
}

impl Default for Beat {
    /// The official server's.
    fn default() -> Self {
        Self {
            every: Duration::from_secs(25),
            answer: Duration::from_secs(20),
        }
    }
}

/// What every connection of the endpoint uses.
pub(crate) struct SocketIo {
    pub config: SocketIoConfig,
    pub hub: Arc<RealtimeHub>,
    pub engine: Arc<Engine>,
    pub beat: Beat,
    leaving: Option<gone::Leaving>,
}

impl SocketIo {
    pub fn new(
        config: SocketIoConfig,
        hub: Arc<RealtimeHub>,
        engine: Arc<Engine>,
        beat: Beat,
    ) -> Self {
        Self {
            leaving: gone::Leaving::of(&config, &engine),
            config,
            hub,
            engine,
            beat,
        }
    }
}

/// The endpoint at the configured path.
pub(crate) fn socketio_router(io: SocketIo) -> Result<Router, BlokError> {
    let problems = io.config.problems();
    if !problems.is_empty() {
        return Err(BlokError::new(
            "invalid_socketio",
            format!("blok.json realtime.socketio: {}.", problems.join("; ")),
            "server",
            ErrorCategory::Configuration,
        ));
    }
    let bare = io.config.bare_path().to_owned();
    let io = Arc::new(io);
    if io.leaving.is_some()
        && let Ok(runtime) = tokio::runtime::Handle::try_current()
    {
        runtime.spawn(gone::watch(Arc::downgrade(&io)));
    }
    Ok(Router::new()
        .route(&bare, get(open))
        .route(&format!("{bare}/"), get(open))
        .with_state(io))
}

#[derive(Debug, Deserialize)]
struct Handshake {
    #[serde(rename = "EIO")]
    version: Option<String>,
    transport: Option<String>,
    /// What the client gave in its `query` option.
    #[serde(flatten)]
    own: BTreeMap<String, String>,
}

/// The answer the official server gives a transport or protocol it does not speak.
fn unsupported(code: u8, message: &str) -> Response {
    let body = json!({ "code": code, "message": message });
    (StatusCode::BAD_REQUEST, Json(body)).into_response()
}

async fn open(
    State(io): State<Arc<SocketIo>>,
    peer: Option<ConnectInfo<SocketAddr>>,
    Query(asked): Query<Handshake>,
    headers: HeaderMap,
    ws: Option<WebSocketUpgrade>,
) -> Response {
    if asked.version.as_deref() != Some("4") {
        return unsupported(5, "Unsupported protocol version");
    }
    let Some(ws) = ws.filter(|_| asked.transport.as_deref() == Some("websocket")) else {
        return unsupported(
            0,
            "Transport unknown: connect with { transports: [\"websocket\"] }",
        );
    };
    let ip = caller_addr(peer.as_ref(), &headers).map(|ip| ip.to_string());
    let (headers, foreign) = read_headers(&headers);
    if foreign {
        return cross_site();
    }
    let caller = Caller {
        headers,
        query: asked.own,
        ip,
    };
    ws.max_message_size(MAX_WS_MESSAGE_BYTES)
        .max_frame_size(MAX_WS_MESSAGE_BYTES)
        .on_upgrade(move |socket| socket::drive(socket, io, caller))
}

/// Who opened a connection.
pub(crate) struct Caller {
    headers: Map<String, Value>,
    query: BTreeMap<String, String>,
    /// `None` when the host cannot tell.
    ip: Option<String>,
}

/// The headers by name, and whether another site's page sent them with the browser's cookies.
fn read_headers(headers: &HeaderMap) -> (Map<String, Value>, bool) {
    let texts = || {
        let text = |(name, value): (&axum::http::HeaderName, &axum::http::HeaderValue)| {
            Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
        };
        headers.iter().filter_map(text)
    };
    let request = HttpRequest {
        method: "GET".to_owned(),
        headers: texts()
            .map(|(name, value)| (name, BlokHeaderValue::Single(value)))
            .collect(),
        ..HttpRequest::default()
    };
    let foreign = headers.contains_key("cookie") && blok_http::cross_site(&request);
    let by_name = texts().map(|(name, value)| (name, Value::from(value)));
    (by_name.collect(), foreign)
}

#[cfg(test)]
mod tests;
