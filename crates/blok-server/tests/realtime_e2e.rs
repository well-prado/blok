//! Live TCP E2E tests for native `WebSockets`, Server-Sent Events (SSE),
//! cross-transport broadcasting, live cursor presence, and fail-closed JWT auth.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use blok_engine::EngineBuilder;
use blok_http::JwtHs256Authenticator;
use blok_server::{BlokServerBuilder, ServerConfig};
use futures::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

async fn spawn_server(config: ServerConfig, secret: Option<&str>) -> String {
    let (engine, _) = EngineBuilder::new().build().unwrap();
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
