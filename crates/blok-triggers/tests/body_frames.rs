//! BLOK-319 (ADR 0067): a route with `frames` answers each message of a body that is still open, in
//! order, and never ends well when one of them was not taken.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, BodyDataStream, Bytes, to_bytes};
use axum::http::Request;
use axum::response::Response;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use blok_domain::{BlokError, ErrorCategory, NodeContract, Principal, Workflow};
use blok_engine::{EngineBuilder, NodeContext, NodeHandler};
use blok_http::live::{Heard, Listener, LiveHost};
use blok_http::{Authenticator, HttpRequest, http_binding};
use blok_triggers::{AxumHttpConfig, build_http_router};
use futures::StreamExt;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use serde_json::{Value, json};
use tower::ServiceExt;

const CHAT: &str = "workflows/chat@1";
const TAKE: &str = "workflows/take@1";

/// Answers `ok:<message>`; `bad` fails, `later` fails for now, `quiet` gets no answer, `bye` ends,
/// and `odd` gets something that is no answer.
struct Take(NodeContract, Arc<Mutex<Vec<Value>>>);

#[async_trait]
impl NodeHandler for Take {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        let raw = B64.decode(input["frame"].as_str().unwrap()).unwrap();
        let said = String::from_utf8(raw).unwrap();
        self.1.lock().unwrap().push(input);
        let fails = |code: &str, kind| Err(BlokError::new(code, "No.", "test/take@1", kind));
        match said.as_str() {
            "bad" => fails("bad_message", ErrorCategory::Data),
            "later" => fails("away", ErrorCategory::Dependency).map_err(|e| e.with_retryable(true)),
            "quiet" => Ok(json!({})),
            "odd" => Ok(json!({ "frame": 7 })),
            _ => Ok(json!({ "frame": B64.encode(format!("ok:{said}")), "end": said == "bye" })),
        }
    }
}

/// A server that stops when the flag turns true.
struct Stops(Arc<AtomicBool>);

impl LiveHost for Stops {
    fn listen(&self, _channels: &[String]) -> Box<dyn Listener> {
        Box::new(Stops(Arc::clone(&self.0)))
    }
}

#[async_trait]
impl Listener for Stops {
    async fn next(&mut self) -> Heard {
        while !self.0.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        Heard::Closing
    }
}

/// Everyone is ana, whose token is revoked when the flag turns true.
struct SignsIn(Arc<AtomicBool>);

#[async_trait]
impl Authenticator for SignsIn {
    async fn authenticate(&self, _: &HttpRequest) -> Option<Principal> {
        serde_json::from_value(json!({ "subject": "ana" })).ok()
    }

    async fn revoked(&self, _: &Principal) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

struct App {
    revoked: Arc<AtomicBool>,
    router: Router,
    seen: Arc<Mutex<Vec<Value>>>,
    stop: Arc<AtomicBool>,
}

fn app() -> App {
    let contract = serde_json::from_value(json!({
        "id": "test/take@1", "input": { "type": "object" }, "output": { "type": "object" },
        "errors": ["bad_message", "away"], "retryable": ["away"]
    }))
    .unwrap();
    let route: Workflow = serde_json::from_value(json!({
        "name": "chat",
        "trigger": { "http": {
            "method": "POST", "path": "/chats/:id", "auth": { "mode": "required" }, "errors": { "bad_message": 422, "away": 503 },
            "body": { "type": "object", "required": ["text"], "properties": { "text": { "type": "string" } } },
            "frames": { "run": TAKE, "prefix": { "bytes": 3 }, "contentTypes": ["s2s/proto"],
                "contentType": "application/protobuf", "maxFrameBytes": 64, "idle": "1s" }
        } },
        "steps": [{ "name": "s", "node": "data/map@1", "inputs": { "value": "${request.body.text}" } }],
        "result": { "plain": "${s.value}" }
    }))
    .unwrap();
    let take: Workflow = serde_json::from_value(json!({
        "name": "take",
        "steps": [{ "name": "t", "node": "test/take@1", "inputs": {
            "chat": "${request.params.id}", "frame": "${request.body.frame}", "index": "${request.body.index}" } }],
        "result": "${t}"
    }))
    .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(Take(contract, Arc::clone(&seen))))
        .workflow(CHAT, route.clone())
        .workflow(TAKE, take)
        .build()
        .unwrap();
    let binding = http_binding(CHAT, &route, &BTreeMap::new())
        .unwrap()
        .unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let revoked = Arc::new(AtomicBool::new(false));
    let config = AxumHttpConfig {
        authenticator: Some(Arc::new(SignsIn(Arc::clone(&revoked)))),
        live: Some(Arc::new(Stops(Arc::clone(&stop)))),
        ..AxumHttpConfig::default()
    };
    App {
        revoked,
        router: build_http_router(vec![binding], &Arc::new(engine), &config),
        seen,
        stop,
    }
}

fn frame(text: &str) -> Bytes {
    let length = u8::try_from(text.len()).unwrap();
    Bytes::from([&[0, 0, length], text.as_bytes()].concat())
}

type Sender = UnboundedSender<Result<Bytes, std::io::Error>>;

impl App {
    /// A request that stays open, whose first messages are `said`.
    async fn open(&self, said: &[&str]) -> (Sender, Response) {
        let (send, body) = unbounded();
        for text in said {
            send.unbounded_send(Ok(frame(text))).unwrap();
        }
        let res = self.post("s2s/proto", Body::from_stream(body)).await;
        (send, res)
    }

    async fn post(&self, kind: &str, body: Body) -> Response {
        let req = Request::post("/chats/c1").header("content-type", kind);
        let sent = self.router.clone().oneshot(req.body(body).unwrap());
        sent.await.unwrap()
    }
}

/// The next message of an answer: `None` at a good end, an error at a cut.
async fn heard(answer: &mut BodyDataStream) -> Option<Result<Bytes, ()>> {
    let next = tokio::time::timeout(Duration::from_secs(5), answer.next());
    Some(next.await.unwrap()?.map_err(|_| ()))
}

async fn refusal(res: Response) -> (u16, Value) {
    let status = res.status().as_u16();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn each_message_is_answered_before_the_next_one_is_sent() {
    let app = app();
    let (send, res) = app.open(&["one"]).await;
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["content-type"], "application/protobuf");
    assert_eq!(res.headers()["cache-control"], "no-store, no-transform");
    assert!(!res.headers().contains_key("content-length"));
    let mut answer = res.into_body().into_data_stream();
    assert_eq!(heard(&mut answer).await, Some(Ok(frame("ok:one"))));
    // A message in pieces, after one that gets no answer.
    for piece in [
        frame("quiet"),
        frame("two").slice(..4),
        frame("two").slice(4..),
    ] {
        send.unbounded_send(Ok(piece)).unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(heard(&mut answer).await, Some(Ok(frame("ok:two"))));
    drop(send);
    assert_eq!(heard(&mut answer).await, None, "a good end");
    let seen = app.seen.lock().unwrap();
    let index: Vec<_> = seen.iter().map(|s| s["index"].as_u64().unwrap()).collect();
    assert_eq!(index, [0, 1, 2]);
    assert_eq!(seen[2]["chat"], "c1");
}

#[tokio::test]
async fn a_thousand_messages_in_a_row_are_taken_in_order() {
    let app = app();
    let said: Vec<String> = (0..1_000).map(|n| n.to_string()).collect();
    let body: Vec<u8> = said.iter().flat_map(|text| frame(text)).collect();
    let res = app.post("s2s/proto; v=1", body.into()).await;
    let got = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    let want: Vec<u8> = said
        .iter()
        .flat_map(|text| frame(&format!("ok:{text}")))
        .collect();
    assert_eq!(got, want);
}

#[tokio::test]
async fn a_first_message_that_fails_is_an_ordinary_error() {
    for (said, status, code) in [
        ("bad", 422, "bad_message"),
        ("later", 503, "away"),
        ("odd", 500, "invalid_output"),
    ] {
        let app = app();
        let (send, res) = app.open(&[said]).await;
        let (got, body) = refusal(res).await;
        assert_eq!((got, &body["error"]), (status, &json!(code)), "{body}");
        drop(send);
    }
    let app = app();
    let (_send, res) = app.open(&[&"x".repeat(65)]).await;
    assert_eq!(refusal(res).await.0, 413);
    let (_send, res) = app.open(&[]).await;
    assert_eq!(refusal(res).await.0, 408, "nothing came for `idle`");
    let half = app.post("s2s/proto", frame("half").slice(..5).into()).await;
    assert_eq!(refusal(half).await.0, 400);
    assert!(app.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_later_message_that_fails_cuts_the_answer() {
    for last in ["bad", "later", "odd"] {
        let app = app();
        let (send, res) = app.open(&["one", last, "never"]).await;
        let mut answer = res.into_body().into_data_stream();
        assert_eq!(heard(&mut answer).await, Some(Ok(frame("ok:one"))));
        assert_eq!(heard(&mut answer).await, Some(Err(())), "{last}");
        assert_eq!(app.seen.lock().unwrap().len(), 2, "{last}");
        drop(send);
    }
    // The sender dies in the middle of a message, or says nothing more.
    let app = app();
    for piece in [Some(Ok(frame("two").slice(..4))), None] {
        let (send, res) = app.open(&["one"]).await;
        let mut answer = res.into_body().into_data_stream();
        assert!(heard(&mut answer).await.unwrap().is_ok());
        let quiet = piece.is_none().then(|| send.clone());
        if let Some(piece) = piece {
            send.unbounded_send(piece).unwrap();
        }
        drop(send);
        assert_eq!(heard(&mut answer).await, Some(Err(())));
        drop(quiet);
    }
}

#[tokio::test]
async fn a_revoked_token_gets_no_other_message_taken() {
    let app = app();
    let (send, res) = app.open(&["one"]).await;
    let mut answer = res.into_body().into_data_stream();
    assert_eq!(heard(&mut answer).await, Some(Ok(frame("ok:one"))));
    app.revoked.store(true, Ordering::SeqCst);
    send.unbounded_send(Ok(frame("two"))).unwrap();
    assert_eq!(heard(&mut answer).await, Some(Err(())));
    assert_eq!(app.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn the_workflow_ends_the_answer_and_a_server_that_stops_cuts_it() {
    let app = app();
    let (_send, res) = app.open(&["one", "bye", "never"]).await;
    let got = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    assert_eq!(got, [frame("ok:one"), frame("ok:bye")].concat());
    assert_eq!(app.seen.lock().unwrap().len(), 2);

    let (_send, res) = app.open(&["one"]).await;
    let mut answer = res.into_body().into_data_stream();
    assert!(heard(&mut answer).await.unwrap().is_ok());
    app.stop.store(true, Ordering::SeqCst);
    assert_eq!(heard(&mut answer).await, Some(Err(())));
}

#[tokio::test]
async fn another_content_type_is_an_ordinary_request() {
    let app = app();
    let sent = |body: Value| app.post("application/json", Body::from(body.to_string()));
    let (status, body) = refusal(sent(json!({ "text": "hi" })).await).await;
    assert_eq!((status, body), (200, json!({ "plain": "hi" })));
    assert_eq!(refusal(sent(json!({})).await).await.0, 422);
    assert!(app.seen.lock().unwrap().is_empty());
}
