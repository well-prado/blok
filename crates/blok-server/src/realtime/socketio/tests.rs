//! The endpoint over real connections, with the frames the official client sends.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use blok_domain::{JsonSchema, NodeContract};
use blok_engine::{EngineBuilder, NodeContext, NodeHandler};
use futures::{SinkExt as _, StreamExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::{Error, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use super::*;

/// The three nodes of an app whose workers follow their own environment's runs (`run:<env>:..`).
struct App(NodeContract, Arc<AtomicU64>);

#[async_trait]
impl NodeHandler for App {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        let fail = |code: &str, message: &str| {
            BlokError::new(code, message, "test", ErrorCategory::Permission)
        };
        if self.0.id == "dev/connect-from@1" {
            return Ok(json!({ "join": [format!("run:{}", input["ip"].as_str().unwrap())] }));
        }
        if self.0.id == "dev/connect-token@1" {
            let names: Vec<&String> = input["query"].as_object().unwrap().keys().collect();
            let token = input["query"]["token"].as_str().unwrap();
            return Ok(json!({ "join": [format!("run:{token}:{}", names.len())] }));
        }
        if self.0.id == "dev/connect@1" {
            return match input["headers"]["authorization"].as_str() {
                Some("Bearer lost") => {
                    let err = fail("db_down", "gone");
                    Err(BlokError {
                        category: ErrorCategory::Dependency,
                        ..err
                    })
                }
                Some(key) if key.starts_with("Bearer tr_") => {
                    let expires = input["auth"]["ms"].as_i64();
                    let expires = expires.map(|ms| crate::realtime::now_ms() + ms);
                    Ok(
                        json!({ "session": { "env": key.trim_start_matches("Bearer tr_") },
                        "join": ["run:hello"], "expiresAt": expires }),
                    )
                }
                _ => Err(fail("unauthorized", "unauthorized")),
            };
        }
        // The first answer is the slowest: the order must be the client's all the same.
        let wait = self.1.swap(0, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(wait)).await;
        let id = input["args"][0]["id"].as_str().unwrap_or_default();
        if id == "boom" {
            return Err(BlokError {
                category: ErrorCategory::Internal,
                ..fail("oops", "secret detail")
            });
        }
        if id == "denied" {
            return Err(fail("not_found", "No such run."));
        }
        let env = input["session"]["env"].as_str().unwrap_or_default();
        let channel = if id == "private" {
            "user:ana".to_owned()
        } else {
            format!("run:{env}:{id}")
        };
        let key = if input["event"] == "run:subscribe" {
            "join"
        } else {
            "leave"
        };
        Ok(json!({ key: [channel], "ack": { "ok": id } }))
    }
}

fn node(id: &str, slow: &Arc<AtomicU64>) -> Arc<App> {
    let object = || JsonSchema::kind("object");
    let mut contract = NodeContract::new(id, object(), object());
    contract.errors = ["unauthorized", "db_down", "not_found"]
        .map(str::to_owned)
        .to_vec();
    Arc::new(App(contract, Arc::clone(slow)))
}

struct Server {
    addr: String,
    hub: Arc<RealtimeHub>,
    slow: Arc<AtomicU64>,
}

async fn serve(beat: Beat) -> Server {
    serve_as(beat, true).await
}

/// `peers`: the host knows the address of who connects.
async fn serve_as(beat: Beat, peers: bool) -> Server {
    let slow = Arc::new(AtomicU64::new(0));
    let (engine, _) = EngineBuilder::new()
        .node(node("dev/connect@1", &slow))
        .node(node("dev/connect-from@1", &slow))
        .node(node("dev/connect-token@1", &slow))
        .node(node("dev/runs@1", &slow))
        .build()
        .unwrap();
    let config = serde_json::from_value(json!({ "namespaces": { "/dev-worker": {
        "connect": "dev/connect@1", "channels": ["run:"], "maxChannels": 3,
        "on": { "run:subscribe": "dev/runs@1", "run:unsubscribe": "dev/runs@1" }
    }, "/from": { "connect": "dev/connect-from@1", "ip": true, "channels": ["run:"] },
    "/token": { "connect": { "node": "dev/connect-token@1" }, "query": ["token", "team"], "channels": ["run:"] } } }))
    .unwrap();
    let hub = Arc::new(RealtimeHub::new());
    let router = socketio_router(SocketIo::new(
        config,
        Arc::clone(&hub),
        Arc::new(engine),
        beat,
    ))
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    if peers {
        let router = router.into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move { axum::serve(listener, router).await });
    } else {
        tokio::spawn(async move { axum::serve(listener, router).await });
    }
    Server { addr, hub, slow }
}

struct Client(WebSocketStream<MaybeTlsStream<TcpStream>>);

impl Client {
    async fn open(server: &Server, headers: &[(&'static str, &str)]) -> Result<Self, Error> {
        Self::open_with(server, "", headers).await
    }

    /// `query`: what the official client adds to the address for its `query` option.
    async fn open_with(
        server: &Server,
        query: &str,
        headers: &[(&'static str, &str)],
    ) -> Result<Self, Error> {
        let addr = &server.addr;
        let url = format!("ws://{addr}/socket.io/?{query}EIO=4&transport=websocket");
        let mut request = url.into_client_request()?;
        for (name, value) in headers {
            request.headers_mut().insert(*name, value.parse().unwrap());
        }
        let mut client = Self(connect_async(request).await?.0);
        let hello = client.next().await.unwrap();
        let hello: Value = serde_json::from_str(hello.strip_prefix('0').unwrap()).unwrap();
        assert_eq!(hello["upgrades"], json!([]));
        Ok(client)
    }

    /// Connected to `/dev-worker` as the environment `env`.
    async fn worker(server: &Server, env: &str, auth: &str) -> Self {
        let key = format!("Bearer tr_{env}");
        let mut client = Self::open(server, &[("authorization", &key)])
            .await
            .unwrap();
        client.say(&format!("40/dev-worker,{auth}")).await;
        let answer = client.next().await.unwrap();
        assert!(answer.starts_with("40/dev-worker,{\"sid\":"), "{answer}");
        client
    }

    async fn say(&mut self, text: &str) {
        self.0.send(Message::Text(text.to_owned())).await.unwrap();
    }

    /// The next text, or none once the server closed.
    async fn next(&mut self) -> Option<String> {
        match timeout(Duration::from_secs(3), self.0.next())
            .await
            .unwrap()
        {
            Some(Ok(Message::Text(text))) => Some(text),
            Some(Ok(Message::Close(_)) | Err(_)) | None => None,
            Some(Ok(other)) => panic!("{other:?}"),
        }
    }

    async fn silent(&mut self) {
        let heard = timeout(Duration::from_millis(80), self.0.next()).await;
        assert!(heard.is_err(), "{heard:?}");
    }
}

fn notify(id: &str) -> Value {
    json!({ "event": "run:notify", "args": [{ "version": "1", "run": { "friendlyId": id } }] })
}

#[tokio::test]
async fn a_worker_hears_the_runs_it_subscribed_to_and_no_others() {
    let server = serve(Beat::default()).await;
    let mut a = Client::worker(&server, "a", "").await;
    let mut b = Client::worker(&server, "b", "").await;

    // The connect node's own channel, for both.
    assert_eq!(server.hub.deliver_local("run:hello", json!("hi")), 2);
    let hi = Some(r#"42/dev-worker,["message","hi"]"#.to_owned());
    assert_eq!(a.next().await, hi);
    assert_eq!(b.next().await, hi);

    for client in [&mut a, &mut b] {
        client
            .say(r#"42/dev-worker,7["run:subscribe",{"id":"r1"}]"#)
            .await;
        assert_eq!(
            client.next().await.unwrap(),
            r#"43/dev-worker,7[{"ok":"r1"}]"#
        );
    }
    assert_eq!(server.hub.deliver_local("run:a:r1", notify("r1")), 1);
    assert_eq!(
        a.next().await.unwrap(),
        r#"42/dev-worker,["run:notify",{"run":{"friendlyId":"r1"},"version":"1"}]"#
    );
    b.silent().await;

    // A slow subscribe and the unsubscribe sent after it end as the client asked: gone.
    server.slow.store(60, Ordering::SeqCst);
    a.say(r#"42/dev-worker,["run:subscribe",{"id":"r2"}]"#)
        .await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    a.say(r#"42/dev-worker,["run:unsubscribe",{"id":"r2"}]"#)
        .await;
    a.say(r#"42/dev-worker,8["run:unsubscribe",{"id":"r1"}]"#)
        .await;
    assert_eq!(a.next().await.unwrap(), r#"43/dev-worker,8[{"ok":"r1"}]"#);
    assert_eq!(server.hub.deliver_local("run:a:r1", notify("r1")), 0);
    assert_eq!(server.hub.deliver_local("run:a:r2", notify("r2")), 0);

    // The connections gone, nothing is kept.
    drop((a, b));
    for _ in 0..100 {
        if server.hub.channels().is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{:?}", server.hub.channels());
}

#[tokio::test]
async fn an_event_that_fails_says_so_to_a_client_that_waits() {
    let server = serve(Beat::default()).await;
    let mut a = Client::worker(&server, "a", "").await;
    for (event, id, code) in [
        ("run:subscribe", "denied", "not_found"),
        ("run:subscribe", "boom", "unavailable"),
        ("run:nothing", "x", "unknown_event"),
    ] {
        a.say(&format!(r#"42/dev-worker,1["{event}",{{"id":"{id}"}}]"#))
            .await;
        let answer = a.next().await.unwrap();
        assert!(answer.contains(&format!(r#""code":"{code}""#)), "{answer}");
        assert!(!answer.contains("secret"), "{answer}");
    }
    // A channel outside "channels" is not joined, whatever the node says.
    a.say(r#"42/dev-worker,2["run:subscribe",{"id":"private"}]"#)
        .await;
    a.next().await.unwrap();
    assert_eq!(server.hub.deliver_local("user:ana", json!(1)), 0);
}

#[tokio::test]
async fn a_client_the_node_refuses_is_told_and_one_it_cannot_check_comes_back() {
    let server = serve(Beat::default()).await;
    let mut stranger = Client::open(&server, &[]).await.unwrap();
    stranger.say("40/dev-worker,").await;
    let refused = stranger.next().await.unwrap();
    assert_eq!(
        refused,
        r#"44/dev-worker,{"data":{"code":"unauthorized"},"message":"unauthorized"}"#
    );
    // Not in: its events are not answered, and it hears nothing.
    stranger
        .say(r#"42/dev-worker,1["run:subscribe",{"id":"r1"}]"#)
        .await;
    stranger.silent().await;
    assert_eq!(server.hub.channels(), []);
    stranger.say("40/admin,").await;
    assert!(stranger.next().await.unwrap().contains("Invalid namespace"));

    let mut lost = Client::open(&server, &[("authorization", "Bearer lost")])
        .await
        .unwrap();
    lost.say("40/dev-worker,").await;
    assert_eq!(lost.next().await, None);

    let page = [("cookie", "sid=1"), ("origin", "https://evil.example")];
    assert!(Client::open(&server, &page).await.is_err());
    let polling = format!("http://{}/socket.io/?EIO=4&transport=polling", server.addr);
    let answer = reqwest::get(polling).await.unwrap();
    assert_eq!(answer.status(), 400);
}

#[tokio::test]
async fn a_session_ends_when_it_expires_and_a_silent_client_is_let_go() {
    let beat = Beat {
        every: Duration::from_millis(100),
        answer: Duration::from_millis(100),
    };
    let server = serve(beat).await;
    let mut a = Client::worker(&server, "a", r#"{"ms":150}"#).await;
    let mut said = Vec::new();
    while let Some(text) = a.next().await {
        if text == "2" {
            a.say("3").await;
        }
        said.push(text);
    }
    // Alive while it answers; out at its hour; and closed later, being in no namespace.
    assert_eq!(said, ["2", "41/dev-worker,"]);

    let mut b = Client::worker(&server, "b", "").await;
    assert_eq!(b.next().await.unwrap(), "2");
    assert_eq!(b.next().await, None);

    // The server stopping ends the others.
    let mut c = Client::worker(&server, "c", "").await;
    server.hub.close();
    assert_eq!(c.next().await, None);
}

#[tokio::test]
async fn a_connection_joins_as_many_channels_as_its_namespace_allows() {
    let server = serve(Beat::default()).await;
    let mut a = Client::worker(&server, "a", "").await;
    // With "run:hello", three: r1 asked for twice counts once, and r3 waits until one is left.
    for (event, id) in [
        ("subscribe", "r1"),
        ("subscribe", "r1"),
        ("subscribe", "r2"),
        ("subscribe", "r3"),
    ] {
        a.say(&format!(
            r#"42/dev-worker,1["run:{event}",{{"id":"{id}"}}]"#
        ))
        .await;
        a.next().await.unwrap();
    }
    let heard = |id: &str| {
        server
            .hub
            .deliver_local(&format!("run:a:{id}"), Value::Null)
    };
    assert_eq!([heard("r1"), heard("r2"), heard("r3")], [1, 1, 0]);
    a.next().await.unwrap();
    a.next().await.unwrap();
    for (event, id) in [("unsubscribe", "r1"), ("subscribe", "r3")] {
        a.say(&format!(
            r#"42/dev-worker,1["run:{event}",{{"id":"{id}"}}]"#
        ))
        .await;
        a.next().await.unwrap();
    }
    assert_eq!([heard("r1"), heard("r2"), heard("r3")], [0, 1, 1]);
}

#[tokio::test]
async fn the_connect_node_gets_the_address_or_is_not_asked() {
    let server = serve(Beat::default()).await;
    for (headers, channel) in [
        (vec![], "run:127.0.0.1"),
        // A proxy on this machine: the entry it added, not the one the client wrote.
        (
            vec![("x-forwarded-for", "10.9.9.9, 203.0.113.9")],
            "run:203.0.113.9",
        ),
    ] {
        let mut client = Client::open(&server, &headers).await.unwrap();
        client.say("40/from,").await;
        assert!(client.next().await.unwrap().starts_with("40/from,"));
        assert_eq!(server.hub.deliver_local(channel, json!(1)), 1, "{channel}");
    }

    let blind = serve_as(Beat::default(), false).await;
    let mut client = Client::open(&blind, &[]).await.unwrap();
    client.say("40/from,").await;
    assert_eq!(client.next().await, None);
}

#[tokio::test]
async fn a_client_may_sign_in_with_its_query_and_the_node_gets_only_what_it_asked_for() {
    let server = serve(Beat::default()).await;
    let query = "token=a%2Db&other=1&";
    let mut client = Client::open_with(&server, query, &[]).await.unwrap();
    client.say("40/token,").await;
    let answer = client.next().await.unwrap();
    assert!(answer.starts_with("40/token,{\"sid\":"), "{answer}");
    assert_eq!(server.hub.deliver_local("run:a-b:1", json!("hi")), 1);
}

/// Hands what it is told to the test.
struct Left(NodeContract, tokio::sync::mpsc::UnboundedSender<Value>);

#[async_trait]
impl NodeHandler for Left {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        self.1.send(input).unwrap();
        Ok(json!({}))
    }
}

/// BLOK-373: a client that says it leaves, one whose time is up and one that is just gone.
#[tokio::test]
async fn the_disconnect_node_is_told_however_the_client_left() {
    let (heard, mut told) = tokio::sync::mpsc::unbounded_channel();
    let object = || JsonSchema::kind("object");
    let left = Left(NodeContract::new("dev/left@1", object(), object()), heard);
    let db = blok_store_sql::SqlStore::in_memory_sqlite().await.unwrap();
    let (engine, _) = EngineBuilder::new()
        .node(node("dev/connect@1", &Arc::default()))
        .node(Arc::new(left))
        .sql(Arc::new(db))
        .build()
        .unwrap();
    let config = serde_json::from_value(json!({ "namespaces": { "/dev-worker": {
        "connect": "dev/connect@1", "disconnect": "dev/left@1", "channels": ["run:"]
    } } }))
    .unwrap();
    let hub = Arc::new(RealtimeHub::new());
    let io = SocketIo::new(config, Arc::clone(&hub), Arc::new(engine), Beat::default());
    let router = socketio_router(io).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move { axum::serve(listener, router).await });
    let server = Server {
        addr,
        hub,
        slow: Arc::default(),
    };

    let mut a = Client::worker(&server, "a", "").await;
    let _expires = Client::worker(&server, "b", r#"{"ms":100}"#).await;
    let c = Client::worker(&server, "c", "").await;
    a.say("41/dev-worker,").await;
    drop(c);
    let mut names = Vec::new();
    for _ in 0..3 {
        let input = timeout(Duration::from_secs(5), told.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (&input["namespace"], &input["others"]),
            (&json!("/dev-worker"), &json!(0))
        );
        names.push(input["session"]["env"].as_str().unwrap().to_owned());
    }
    names.sort();
    assert_eq!(names, ["a", "b", "c"]);
    // Out already: the end of the connection tells nothing more.
    drop(a);
    assert!(
        timeout(Duration::from_millis(100), told.recv())
            .await
            .is_err()
    );
}
