//! Live TCP E2E tests for native `WebSockets`, Server-Sent Events (SSE),
//! cross-transport broadcasting, live cursor presence, and fail-closed JWT auth.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use blok_domain::{BlokError, JsonSchema, NodeContract};
use blok_engine::{
    Engine, EngineBuilder, KvDeliver as _, KvOp, KvStore, NodeContext, NodeHandler,
    REVOKED_CHANNEL, revoked_id_key,
};
use blok_http::{JwtHs256Authenticator, RevocationCheck};
use blok_server::{BlokServerBuilder, RealtimeHub, ServerConfig};
use futures::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

async fn spawn_server(config: ServerConfig, secret: Option<&str>) -> String {
    let (engine, _) = EngineBuilder::new().build().unwrap();
    spawn_with(engine, config, secret).await
}

async fn spawn_with(engine: Engine, config: ServerConfig, secret: Option<&str>) -> String {
    let mut builder =
        BlokServerBuilder::new(Arc::new(engine), vec![], BTreeMap::new()).config(config);
    if let Some(s) = secret {
        builder = builder.authenticator(Arc::new(JwtHs256Authenticator::new(s)));
    }
    let router = builder.build().unwrap().into_router();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    format!("{addr}")
}

async fn next_ws_json<S>(ws: &mut S) -> Value
where
    S: futures::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    let msg = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .expect("timed out waiting for WS frame")
        .expect("WS stream ended")
        .expect("WS error");
    match msg {
        Message::Text(txt) => serde_json::from_str(&txt).unwrap(),
        other => panic!("expected text frame, got {other:?}"),
    }
}

#[tokio::test]
async fn websocket_sse_presence_cursors_and_http_publish_work_live_over_tcp() {
    let addr = spawn_server(
        ServerConfig {
            enable_studio: false,
            enable_mcp: false,
            enable_realtime: true,
            realtime_require_auth: false,
            enforce_runtime_readiness: false,
            ..ServerConfig::default()
        },
        None,
    )
    .await;

    let channel = "plane-issue-CORE-1";
    let (mut ws_a, _) = connect_async(format!(
        "ws://{addr}/__blok/realtime/ws/{channel}?name=alice"
    ))
    .await
    .unwrap();
    let sync_a = next_ws_json(&mut ws_a).await;
    assert_eq!(sync_a["event"], "presence.sync");
    assert_eq!(sync_a["self"]["subject"], "alice");
    assert_eq!(sync_a["members"].as_array().unwrap().len(), 1);

    // Connect a second WebSocket peer ("bob") -> alice receives `presence.join`
    let (mut ws_b, _) = connect_async(format!("ws://{addr}/__blok/realtime/ws/{channel}?name=bob"))
        .await
        .unwrap();
    let sync_b = next_ws_json(&mut ws_b).await;
    assert_eq!(sync_b["event"], "presence.sync");
    assert_eq!(sync_b["members"].as_array().unwrap().len(), 2);

    let join_ev = next_ws_json(&mut ws_a).await;
    assert_eq!(join_ev["event"], "presence.join");
    assert_eq!(join_ev["sender"], "bob");

    // Connect a live SSE subscriber ("carol") to the SAME room
    let http = reqwest::Client::new();
    let mut sse_res = http
        .get(format!(
            "http://{addr}/__blok/realtime/sse/{channel}?name=carol"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_res.status(), 200);
    assert!(
        sse_res
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .contains("text/event-stream")
    );

    // First SSE chunk carries `presence.sync` with 3 live members
    let first_chunk = tokio::time::timeout(Duration::from_secs(3), sse_res.chunk())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let first_text = String::from_utf8_lossy(&first_chunk);
    assert!(
        first_text.contains("event: presence.sync"),
        "got: {first_text}"
    );
    assert!(first_text.contains("carol"));

    // Drain carol's join on ws_a and ws_b
    let _ = next_ws_json(&mut ws_a).await;
    let _ = next_ws_json(&mut ws_b).await;

    // 1. Live cursor presence update from alice -> received by bob (WS) AND carol (SSE)
    ws_a.send(Message::Text(
        json!({ "type": "presence", "meta": { "cursor": { "x": 140, "y": 280 } } }).to_string(),
    ))
    .await
    .unwrap();
    let cursor_b = next_ws_json(&mut ws_b).await;
    assert_eq!(cursor_b["event"], "presence.update");
    assert_eq!(cursor_b["payload"]["member"]["meta"]["cursor"]["x"], 140);
    let _ = next_ws_json(&mut ws_a).await;

    let sse_cursor = tokio::time::timeout(Duration::from_secs(3), sse_res.chunk())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let sse_cursor_text = String::from_utf8_lossy(&sse_cursor);
    assert!(sse_cursor_text.contains("event: presence.update"));
    assert!(sse_cursor_text.contains("\"x\":140"));

    // 2. HTTP POST publish bridge -> delivered to ALL WS and SSE clients in the room
    let pub_res: Value = http
        .post(format!(
            "http://{addr}/__blok/realtime/publish/{channel}?name=workflow-bot"
        ))
        .json(&json!({ "event": "issue.updated", "payload": { "state": "Done" } }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pub_res["delivered"], 3);

    let ws_pub = next_ws_json(&mut ws_a).await;
    assert_eq!(ws_pub["event"], "issue.updated");
    assert_eq!(ws_pub["payload"]["state"], "Done");
    let _ = next_ws_json(&mut ws_b).await;

    let sse_pub = tokio::time::timeout(Duration::from_secs(3), sse_res.chunk())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let sse_pub_text = String::from_utf8_lossy(&sse_pub);
    assert!(sse_pub_text.contains("event: issue.updated"));
    assert!(sse_pub_text.contains("Done"));

    // 3. Presence & Channels inspection APIs
    let presence: Value = http
        .get(format!("http://{addr}/__blok/realtime/presence/{channel}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(presence["count"], 3);

    let channels: Value = http
        .get(format!("http://{addr}/__blok/realtime/channels"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(channels["channels"][0]["channel"], channel);
    assert_eq!(channels["channels"][0]["members"], 3);

    // 4. Bob disconnects -> RAII PresenceGuard automatically broadcasts `presence.leave`
    ws_b.close(None).await.unwrap();
    drop(ws_b);
    let leave_ev = next_ws_json(&mut ws_a).await;
    assert_eq!(leave_ev["event"], "presence.leave");
    assert_eq!(leave_ev["sender"], "bob");

    let after: Value = http
        .get(format!("http://{addr}/__blok/realtime/presence/{channel}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after["count"], 2);
}

#[tokio::test]
async fn realtime_auth_fails_closed_without_valid_jwt_and_accepts_bearer_token() {
    let secret = "realtime-test-hs256-secret";
    let addr = spawn_server(
        ServerConfig {
            enable_studio: false,
            enable_mcp: false,
            enable_realtime: true,
            realtime_require_auth: true,
            enforce_runtime_readiness: false,
            ..ServerConfig::default()
        },
        Some(secret),
    )
    .await;

    let http = reqwest::Client::new();
    let denied = http
        .get(format!("http://{addr}/__blok/realtime/presence/room-1"))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 401);

    let token = blok_http::sign_jwt_hs256(
        secret.as_bytes(),
        &json!({ "sub": "usr_realtime_42", "exp": 4_102_444_800_i64 }),
    );
    let (mut ws, _) = connect_async(format!(
        "ws://{addr}/__blok/realtime/ws/room-1?token={token}"
    ))
    .await
    .unwrap();
    let sync = next_ws_json(&mut ws).await;
    assert_eq!(sync["event"], "presence.sync");
    assert_eq!(sync["self"]["subject"], "usr_realtime_42");
}

#[tokio::test]
async fn a_user_or_tenant_channel_is_its_owners_alone() {
    let secret = "realtime-test-hs256-secret";
    let addr = spawn_server(
        ServerConfig {
            enable_studio: false,
            enable_mcp: false,
            enable_realtime: true,
            realtime_require_auth: true,
            enforce_runtime_readiness: false,
            ..ServerConfig::default()
        },
        Some(secret),
    )
    .await;
    let token = |sub: &str, tenant: &str| {
        blok_http::sign_jwt_hs256(
            secret.as_bytes(),
            &json!({ "sub": sub, "tenant_id": tenant, "exp": 4_102_444_800_i64 }),
        )
    };
    let (ana, bob) = (token("usr_ana", "t_acme"), token("usr_bob", "t_other"));
    let http = reqwest::Client::new();
    let status = |path: String, tok: String| {
        let http = http.clone();
        let addr = addr.clone();
        async move {
            http.get(format!("http://{addr}/__blok/realtime/{path}"))
                .bearer_auth(tok)
                .send()
                .await
                .unwrap()
                .status()
                .as_u16()
        }
    };
    assert_eq!(
        status("presence/user:usr_ana".into(), ana.clone()).await,
        200
    );
    assert_eq!(
        status("presence/user:usr_ana:inbox".into(), ana.clone()).await,
        200
    );
    assert_eq!(
        status("presence/user:usr_ana".into(), bob.clone()).await,
        403
    );
    assert_eq!(
        status("presence/tenant:t_acme".into(), ana.clone()).await,
        200
    );
    assert_eq!(
        status("presence/tenant:t_acme".into(), bob.clone()).await,
        403
    );
    assert_eq!(status("presence/lobby".into(), bob.clone()).await, 200);

    let ws = connect_async(format!(
        "ws://{addr}/__blok/realtime/ws/user:usr_ana?token={bob}"
    ))
    .await;
    assert!(ws.is_err(), "bob must not join ana's channel");

    // ana's private channel is open; bob's channel list does not name it.
    let (_ws, _) = connect_async(format!(
        "ws://{addr}/__blok/realtime/ws/user:usr_ana?token={ana}"
    ))
    .await
    .unwrap();
    let listed: Value = http
        .get(format!("http://{addr}/__blok/realtime/channels"))
        .bearer_auth(&bob)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!listed.to_string().contains("usr_ana"), "{listed}");
}

/// `pages/channel@1`: `page:p1` is ana's to edit and gus's to read; `page:down` finds the database
/// gone; anyone else is refused with an error it declares.
struct PageRule(NodeContract);

#[async_trait]
impl NodeHandler for PageRule {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        let id = &self.0.id;
        match (
            input["channel"].as_str(),
            input["caller"]["subject"].as_str(),
        ) {
            (Some("page:down"), _) => Err(BlokError::unexpected("the database is gone", id)),
            (Some("page:p1"), Some("ana")) => Ok(json!({ "read": true, "write": true })),
            (Some("page:p1"), Some("gus")) => Ok(json!({ "read": true, "write": false })),
            (Some("page:p1"), _) => Err(BlokError::business("no_page", "No such page.", id)),
            _ => Ok(json!({ "read": false, "write": false })),
        }
    }
}

/// A server whose `page:` channels [`PageRule`] decides, and `page:lost:` ones a node it lacks.
async fn spawn_with_page_rule(secret: &str, require_auth: bool) -> String {
    let flag = || JsonSchema::kind("boolean");
    let props = BTreeMap::from([("read".to_owned(), flag()), ("write".to_owned(), flag())]);
    let mut contract = NodeContract::new(
        "pages/channel@1",
        JsonSchema::kind("object"),
        JsonSchema::object(props, vec!["read".to_owned(), "write".to_owned()]).closed(),
    );
    contract.errors = vec!["no_page".to_owned()];
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(PageRule(contract)))
        .build()
        .unwrap();
    let config = ServerConfig {
        enable_studio: false,
        enable_mcp: false,
        realtime_require_auth: require_auth,
        realtime_authorize: BTreeMap::from([
            ("page:".to_owned(), "pages/channel@1".to_owned()),
            ("page:lost:".to_owned(), "pages/none@1".to_owned()),
            ("user:".to_owned(), "pages/channel@1".to_owned()),
        ]),
        enforce_runtime_readiness: false,
        ..ServerConfig::default()
    };
    spawn_with(engine, config, Some(secret)).await
}

fn bearer(secret: &str, sub: &str) -> String {
    let claims = json!({ "sub": sub, "exp": 4_102_444_800_i64 });
    blok_http::sign_jwt_hs256(secret.as_bytes(), &claims)
}

#[tokio::test]
async fn a_node_of_the_app_decides_who_reads_and_writes_a_channel() {
    let secret = "realtime-test-hs256-secret";
    let addr = spawn_with_page_rule(secret, true).await;
    let base = format!("{addr}/__blok/realtime");
    let (ana, gus, eve) = (
        bearer(secret, "ana"),
        bearer(secret, "gus"),
        bearer(secret, "eve"),
    );
    let http = reqwest::Client::new();
    let get = |path: &str, token: &str| {
        let call = http.get(format!("http://{base}/{path}")).bearer_auth(token);
        async move { call.send().await.unwrap() }
    };

    let (mut edits, _) = connect_async(format!("ws://{base}/ws/page:p1?token={ana}"))
        .await
        .unwrap();
    assert_eq!(next_ws_json(&mut edits).await["event"], "presence.sync");
    let (mut reads, _) = connect_async(format!("ws://{base}/ws/page:p1?token={gus}"))
        .await
        .unwrap();
    assert_eq!(next_ws_json(&mut reads).await["event"], "presence.sync");
    assert_eq!(next_ws_json(&mut edits).await["event"], "presence.join");

    // A reader's publish is answered with an error and reaches nobody; the editor's reaches both.
    for text in [
        json!({ "type": "publish", "event": "edit", "payload": "gus" }).to_string(),
        "plain text".to_owned(),
    ] {
        reads.send(Message::Text(text)).await.unwrap();
        assert_eq!(next_ws_json(&mut reads).await["error"], "forbidden_channel");
    }
    let edit = json!({ "type": "publish", "event": "edit", "payload": "ana" });
    edits.send(Message::Text(edit.to_string())).await.unwrap();
    assert_eq!(next_ws_json(&mut edits).await["payload"], "ana");
    assert_eq!(next_ws_json(&mut reads).await["payload"], "ana");

    // The same rule on every other way in.
    assert!(
        connect_async(format!("ws://{base}/ws/page:p1?token={eve}"))
            .await
            .is_err()
    );
    for path in ["sse/page:p1", "presence/page:p1"] {
        assert_eq!(get(path, &eve).await.status(), 403, "{path}");
        assert_eq!(get(path, &gus).await.status(), 200, "{path}");
    }
    for (token, status) in [(&ana, 202), (&gus, 403), (&eve, 403)] {
        let body = json!({ "event": "edit", "payload": 1 });
        let sent = http
            .post(format!("http://{base}/publish/page:p1"))
            .bearer_auth(token)
            .json(&body)
            .send();
        assert_eq!(sent.await.unwrap().status(), status);
    }
    let seen_by_gus = get("channels", &gus).await.text().await.unwrap();
    assert!(seen_by_gus.contains("page:p1"), "{seen_by_gus}");
    let seen_by_eve = get("channels", &eve).await.text().await.unwrap();
    assert!(!seen_by_eve.contains("page:p1"), "{seen_by_eve}");

    // The longest prefix decides, and a rule whose node is gone or fails lets nobody in.
    assert!(
        !get("presence/page:lost:1", &ana)
            .await
            .status()
            .is_success()
    );
    assert_eq!(get("presence/page:down", &ana).await.status(), 503);
    // A rule narrows an owner's channel (this node answers false for it), never opens another's.
    assert_eq!(get("presence/user:ana", &ana).await.status(), 403);
    assert_eq!(get("presence/user:ana", &eve).await.status(), 403);
    assert_eq!(get("presence/lobby", &eve).await.status(), 200);
}

#[tokio::test]
async fn a_channel_rule_sees_an_anonymous_caller_as_null() {
    let addr = spawn_with_page_rule("realtime-test-hs256-secret", false).await;
    // The name a visitor gives is not who they are.
    let url = format!("http://{addr}/__blok/realtime/presence/page:p1?name=ana");
    assert_eq!(reqwest::get(url).await.unwrap().status(), 403);
}

/// The tokens marked as revoked.
#[derive(Default)]
struct Marks(Mutex<BTreeSet<String>>);

#[async_trait]
impl KvStore for Marks {
    async fn call(&self, op: KvOp) -> Result<Value, BlokError> {
        let KvOp::Get { key, .. } = op else {
            return Ok(Value::Null);
        };
        let held = self.0.lock().unwrap().contains(&key);
        Ok(if held { json!(true) } else { Value::Null })
    }
}

#[tokio::test]
async fn a_revoked_token_closes_the_connections_it_holds_open_and_no_other() {
    let secret = "realtime-test-hs256-secret";
    let (hub, marks) = (Arc::new(RealtimeHub::new()), Arc::new(Marks::default()));
    let door = RevocationCheck::new(
        Arc::new(JwtHs256Authenticator::new(secret)),
        Arc::clone(&marks) as Arc<dyn KvStore>,
    );
    let (engine, _) = EngineBuilder::new().build().unwrap();
    let router = BlokServerBuilder::new(Arc::new(engine), vec![], BTreeMap::new())
        .config(ServerConfig {
            enable_studio: false,
            enable_mcp: false,
            realtime_require_auth: true,
            enforce_runtime_readiness: false,
            ..ServerConfig::default()
        })
        .authenticator(Arc::new(door))
        .realtime_hub(Arc::clone(&hub))
        .build()
        .unwrap()
        .into_router();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await });

    let url = |scheme: &str, kind: &str, jti: &str| {
        let claims = json!({ "sub": "ana", "jti": jti, "exp": 4_102_444_800_i64 });
        let token = blok_http::sign_jwt_hs256(secret.as_bytes(), &claims);
        format!("{scheme}://{addr}/__blok/realtime/{kind}/lobby?token={token}")
    };
    let (mut lost, _) = connect_async(url("ws", "ws", "lost")).await.unwrap();
    let (mut kept, _) = connect_async(url("ws", "ws", "kept")).await.unwrap();
    let sse = reqwest::get(url("http", "sse", "lost")).await.unwrap();

    // A client that publishes the notice itself signs nobody out.
    let forged = json!({ "type": "publish", "payload": revoked_id_key("kept") });
    kept.send(Message::Text(forged.to_string())).await.unwrap();

    let key = revoked_id_key("lost");
    marks.0.lock().unwrap().insert(key.clone());
    hub.deliver(REVOKED_CHANNEL, json!(key));
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Message::Close(why) = lost.next().await.unwrap().unwrap() {
                return why.unwrap();
            }
        }
    });
    let why = closed.await.unwrap();
    assert_eq!(
        (u16::from(why.code), &*why.reason),
        (1008, "session_revoked")
    );
    let ended = tokio::time::timeout(Duration::from_secs(5), sse.text());
    assert!(ended.await.unwrap().unwrap().contains("presence.sync"));

    hub.deliver_local("lobby", json!("still here"));
    let heard = tokio::time::timeout(Duration::from_secs(5), async {
        while next_ws_json(&mut kept).await["payload"] != "still here" {}
    });
    heard.await.unwrap();
    assert!(connect_async(url("ws", "ws", "lost")).await.is_err());
}

fn socketio_config(namespaces: &Value) -> ServerConfig {
    ServerConfig {
        enable_studio: false,
        enable_mcp: false,
        enforce_runtime_readiness: false,
        realtime_socketio: serde_json::from_value(json!({ "namespaces": namespaces })).unwrap(),
        ..ServerConfig::default()
    }
}

#[tokio::test]
async fn a_socketio_namespace_keeps_its_channels_for_the_app() {
    let config =
        socketio_config(&json!({ "/w": { "connect": "w/connect@1", "channels": ["run:"] } }));
    let addr = spawn_server(config, None).await;
    for (channel, status) in [("run:1", 403), ("lobby", 200)] {
        let url = format!("http://{addr}/__blok/realtime/presence/{channel}");
        assert_eq!(
            reqwest::get(url).await.unwrap().status(),
            status,
            "{channel}"
        );
    }
    // Served at its path, with and without the last slash.
    for path in ["socket.io", "socket.io/"] {
        let url = format!("http://{addr}/{path}?EIO=4&transport=polling");
        assert_eq!(reqwest::get(url).await.unwrap().status(), 400, "{path}");
    }
}

#[tokio::test]
async fn a_socketio_path_that_is_a_route_or_no_path_is_refused_at_start() {
    let route = json!({ "name": "sockets", "version": "1", "steps": [], "result": {},
        "trigger": { "http": { "method": "GET", "path": "/socket.io" } } });
    let route = serde_json::from_value(route).unwrap();
    let build = |config: ServerConfig, workflows| {
        let (engine, _) = EngineBuilder::new().build().unwrap();
        let builder = BlokServerBuilder::new(Arc::new(engine), workflows, BTreeMap::new());
        builder.config(config).build().unwrap_err()
    };
    let twice = build(
        socketio_config(&json!({})),
        vec![("workflows/sockets@1".to_owned(), route)],
    );
    assert_eq!(twice.code.as_str(), "duplicate_route");
    for path in ["/a/:id", "//", "", "a", "/health/", "/__blok/realtime"] {
        let mut config = socketio_config(&json!({}));
        config.realtime_socketio.as_mut().unwrap().path = path.to_owned();
        let refused = build(config, vec![]);
        assert_eq!(refused.code.as_str(), "invalid_socketio", "{path}");
    }
}

#[tokio::test]
async fn an_event_name_with_a_line_break_reaches_nobody_and_the_sse_stream_goes_on() {
    let addr = spawn_server(
        ServerConfig {
            enable_realtime: true,
            realtime_require_auth: false,
            enforce_runtime_readiness: false,
            ..ServerConfig::default()
        },
        None,
    )
    .await;
    let http = reqwest::Client::new();
    let base = format!("http://{addr}/__blok/realtime");
    let mut sse = http.get(format!("{base}/sse/orders")).send().await.unwrap();
    let (mut ws, _) = connect_async(format!("ws://{addr}/__blok/realtime/ws/orders"))
        .await
        .unwrap();
    let _ = next_ws_json(&mut ws).await;

    let long = "x".repeat(129);
    for name in ["a\nb", "a\rb", "", long.as_str()] {
        let frame = json!({ "type": "publish", "event": name, "payload": 1 });
        ws.send(Message::Text(frame.to_string())).await.unwrap();
        assert_eq!(next_ws_json(&mut ws).await["error"], "invalid_event");
        let posted = http.post(format!("{base}/publish/orders"));
        let posted = posted.json(&json!({ "event": name })).send().await.unwrap();
        assert_eq!(posted.status(), 400, "{name:?}");
    }

    let posted = http.post(format!("{base}/publish/orders"));
    let posted = posted.json(&json!({ "event": "order.paid" }));
    posted.send().await.unwrap();
    let mut heard = String::new();
    while !heard.contains("event: order.paid") {
        let chunk = tokio::time::timeout(Duration::from_secs(3), sse.chunk());
        let chunk = chunk.await.unwrap().unwrap();
        heard.push_str(&String::from_utf8_lossy(
            &chunk.expect("the stream goes on"),
        ));
    }
}
