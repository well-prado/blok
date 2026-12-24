//! BLOK-273 (ADR 0062): a route with `lines` hands an NDJSON body over in batches while it arrives,
//! holds the sender back to the app's pace, and seals only a body that came whole; a route that
//! reads `${request.rawBase64}` gets the bytes of any body, and `maxBodyBytes` answers 413.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::io::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::Request;
use blok_domain::{BlokError, ErrorCategory, NodeContract, Workflow};
use blok_engine::{Engine, EngineBuilder, NodeContext, NodeHandler};
use blok_http::http_binding;
use blok_triggers::{AxumHttpConfig, build_http_router};
use flate2::Compression;
use flate2::write::GzEncoder;
use futures::StreamExt;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;

const ITEMS: &str = "workflows/items@1";
const TAKE: &str = "workflows/take@1";

/// Remembers each batch it takes; refuses one that holds the value `"bad"`.
struct Take {
    contract: NodeContract,
    seen: Arc<Mutex<Vec<Value>>>,
    pause: Duration,
}

#[async_trait]
impl NodeHandler for Take {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        tokio::time::sleep(self.pause).await;
        let lines = input["lines"].as_array().unwrap().clone();
        if lines.iter().any(|l| l["value"] == "bad") {
            return Err(BlokError::new(
                "bad_item",
                "An item is bad.",
                "test/take@1",
                ErrorCategory::Data,
            ));
        }
        let taken = lines.len();
        self.seen.lock().unwrap().push(input);
        Ok(json!({ "taken": taken, "note": "text is not summed" }))
    }
}

struct App {
    router: Router,
    seen: Arc<Mutex<Vec<Value>>>,
}

impl App {
    fn sizes(&self) -> Vec<usize> {
        let seen = self.seen.lock().unwrap();
        seen.iter()
            .map(|b| b["lines"].as_array().unwrap().len())
            .collect()
    }
}

fn app(more: &Value, pause: Duration) -> App {
    let contract: NodeContract = serde_json::from_value(json!({
        "id": "test/take@1",
        "input": { "type": "object", "properties": { "batch": { "type": "string" }, "lines": { "type": "array" } } },
        "output": { "type": "object" },
        "errors": ["bad_item"]
    }))
    .unwrap();
    let mut http = json!({
        "method": "POST", "path": "/batches/:id/items", "errors": { "bad_item": 422 },
        "lines": { "run": TAKE, "batch": 10, "maxLineBytes": 64 }
    });
    http.as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    let route: Workflow = serde_json::from_value(json!({
        "name": "items", "trigger": { "http": http }, "steps": [{ "name": "s", "node": "data/map@1", "inputs": { "value": "${request.body}" } }],
        "result": "${s.value}"
    }))
    .unwrap();
    let take: Workflow = serde_json::from_value(json!({
        "name": "take",
        "steps": [{ "name": "t", "node": "test/take@1",
                    "inputs": { "batch": "${request.params.id}", "lines": "${request.body.lines}" } }],
        "result": "${t}"
    }))
    .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let node = Take {
        contract,
        seen: Arc::clone(&seen),
        pause,
    };
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(node))
        .workflow(ITEMS, route.clone())
        .workflow(TAKE, take)
        .build()
        .unwrap();
    App {
        router: router(ITEMS, &route, engine),
        seen,
    }
}

fn router(id: &str, wf: &Workflow, engine: Engine) -> Router {
    let binding = http_binding(id, wf, &BTreeMap::new()).unwrap().unwrap();
    build_http_router(vec![binding], &Arc::new(engine), &AxumHttpConfig::default())
}

async fn send(router: &Router, path: &str, kind: &str, body: Body) -> (u16, Value) {
    let req = Request::post(path).header("content-type", kind);
    receive(router, req.body(body).unwrap()).await
}

/// `body` as a sender that compresses it: in gzip, with the length of the compressed bytes.
async fn send_gzip(router: &Router, path: &str, kind: &str, body: &[u8]) -> (u16, Value) {
    let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
    gzip.write_all(body).unwrap();
    let body = gzip.finish().unwrap();
    let req = Request::post(path)
        .header("content-type", kind)
        .header("content-encoding", "GZIP")
        .header("content-length", body.len());
    receive(router, req.body(body.into()).unwrap()).await
}

async fn receive(router: &Router, req: Request<Body>) -> (u16, Value) {
    let res = router.clone().oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

async fn post(app: &App, body: Body) -> (u16, Value) {
    send(
        &app.router,
        "/batches/b1/items",
        "application/x-ndjson",
        body,
    )
    .await
}

#[tokio::test]
async fn lines_go_to_the_taker_in_batches_and_the_route_answers_once_with_the_totals() {
    let app = app(&json!({}), Duration::ZERO);
    let items: Vec<String> = (0..24).map(|n| format!("{{\"n\":{n}}}\n")).collect();
    let mut body = items.concat();
    body.push_str(&"x".repeat(65)); // Over maxLineBytes, and the last line has no newline.
    let (status, out) = post(&app, body.into()).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(
        out,
        json!({ "lines": 25, "tooLarge": 1, "batches": 3, "totals": { "taken": 25 } })
    );
    assert_eq!(app.sizes(), [10, 10, 5]);
    let seen = app.seen.lock().unwrap();
    assert_eq!(seen[2]["batch"], "b1");
    assert_eq!(
        seen[2]["lines"][3],
        json!({ "index": 23, "value": { "n": 23 } })
    );
    assert_eq!(seen[2]["lines"][4]["error"], "line_too_large");
}

#[tokio::test]
async fn the_sender_is_held_back_while_a_batch_runs() {
    let app = app(&json!({}), Duration::from_millis(5));
    let sent = Arc::new(AtomicUsize::new(0));
    let ahead = Arc::new(AtomicUsize::new(0));
    let (counted, most, seen) = (Arc::clone(&sent), Arc::clone(&ahead), Arc::clone(&app.seen));
    // 1,000 lines, pulled one at a time: never more than a batch ahead of what was taken.
    let lines = futures::stream::iter(0..1_000).map(move |n| {
        let done = seen.lock().unwrap().len() * 10;
        let now = counted.fetch_add(1, Ordering::SeqCst) + 1;
        most.fetch_max(now - done, Ordering::SeqCst);
        Ok::<_, std::io::Error>(Bytes::from(format!("{n}\n")))
    });
    let (status, out) = post(&app, Body::from_stream(lines)).await;
    assert_eq!((status, &out["totals"]["taken"]), (200, &json!(1_000)));
    assert_eq!(sent.load(Ordering::SeqCst), 1_000);
    assert!(ahead.load(Ordering::SeqCst) <= 11, "{ahead:?}");
}

#[tokio::test]
async fn lines_of_a_quiet_sender_run_before_its_body_ends() {
    let app = app(&json!({}), Duration::ZERO);
    let seen = Arc::clone(&app.seen);
    let body = futures::stream::unfold(0, move |step| {
        let seen = Arc::clone(&seen);
        async move {
            if step == 1 {
                tokio::time::sleep(Duration::from_millis(1_500)).await;
                assert_eq!(seen.lock().unwrap().len(), 1, "the first line waited");
            }
            (step < 2).then(|| (Ok::<_, std::io::Error>(format!("{step}\n")), step + 1))
        }
    });
    let (status, out) = post(&app, Body::from_stream(body)).await;
    assert_eq!((status, &out["batches"]), (200, &json!(2)));
}

#[tokio::test]
async fn a_failed_batch_or_a_bad_line_ends_the_request_with_its_error() {
    let app = app(&json!({}), Duration::ZERO);
    let body = format!("{}\"bad\"\n{}", "1\n".repeat(10), "2\n".repeat(50));
    let (status, out) = post(&app, body.into()).await;
    assert_eq!((status, &out["error"]), (422, &json!("bad_item")), "{out}");
    assert_eq!(app.sizes(), [10], "what came before is kept, nothing after");

    let (status, out) = post(&app, "1\n{oops}\n".into()).await;
    assert_eq!(status, 400, "{out}");
    assert!(out["message"].as_str().unwrap().contains("Line 2"), "{out}");
}

#[tokio::test]
async fn another_content_type_and_a_body_over_the_limit_are_refused() {
    let app = app(&json!({ "maxBodyBytes": 100 }), Duration::ZERO);
    let (status, _) = send(
        &app.router,
        "/batches/b1/items",
        "application/json",
        "1".into(),
    )
    .await;
    assert_eq!(status, 415);
    let (status, out) = post(&app, "1\n".repeat(51).into()).await;
    assert_eq!((status, &out["error"]), (413, &json!("payload_too_large")));
    assert_eq!(post(&app, "1\n".repeat(50).into()).await.0, 200);
}

/// BLOK-301: a client that names its NDJSON otherwise, as the Trigger.dev SDK does.
#[tokio::test]
async fn a_content_type_the_route_names_is_taken() {
    let lines = json!({ "run": TAKE, "contentTypes": ["application/json"] });
    let app = app(&json!({ "lines": lines }), Duration::ZERO);
    let kinds = [
        ("application/json; charset=utf-8", 200),
        ("application/x-ndjson", 200),
        ("text/plain", 415),
    ];
    for (kind, want) in kinds {
        let body = "1\n{\"n\":2}\n".into();
        let (status, out) = send(&app.router, "/batches/b1/items", kind, body).await;
        assert_eq!(status, want, "{kind}: {out}");
    }
    assert_eq!(app.sizes(), [2, 2]);
}

/// BLOK-301: a model's answer, a word every 30 ms and then a long thought. Its words go on soon
/// after they came though the sender never pauses, and the thought does not end the request.
#[tokio::test(start_paused = true)]
async fn words_go_on_after_linger_and_a_quiet_sender_lasts_idle() {
    let words = |more: Value| {
        let mut lines = json!({ "run": TAKE, "batch": 1_000 });
        let own = lines.as_object_mut().unwrap();
        own.extend(more.as_object().unwrap().clone());
        let app = app(&json!({ "lines": lines }), Duration::ZERO);
        let body = futures::stream::unfold(0_u64, |n| async move {
            let pause = if n == 10 { 300_000 } else { 30 };
            tokio::time::sleep(Duration::from_millis(pause)).await;
            (n < 11).then(|| (Ok::<_, std::io::Error>(format!("{n}\n")), n + 1))
        });
        (app, Body::from_stream(body))
    };
    let (patient, body) = words(json!({ "linger": "50ms", "idle": "15m" }));
    let (status, out) = post(&patient, body).await;
    assert_eq!((status, &out["lines"]), (200, &json!(11)), "{out}");
    let sizes = patient.sizes();
    assert!(sizes.iter().all(|size| *size <= 3), "{sizes:?}");
    // Each batch says where it begins, for an upload that resumes.
    let seen = patient.seen.lock().unwrap().clone();
    assert_eq!(seen[1]["lines"][0]["index"], json!(sizes[0]));
    let (hasty, body) = words(json!({}));
    assert_eq!(post(&hasty, body).await.0, 408);
}

/// Over a real connection: the sender dies in the middle of the body, and the route's own workflow
/// (which would seal the batch) never runs, though the lines before it were taken.
#[tokio::test]
async fn a_sender_that_dies_never_seals_its_batch() {
    let sealed = Arc::new(AtomicUsize::new(0));
    let app = app(&json!({}), Duration::ZERO);
    let count = Arc::clone(&sealed);
    let router = app.router.clone().layer(axum::middleware::map_response(
        move |res: axum::response::Response| {
            let count = Arc::clone(&count);
            async move {
                count.fetch_add(usize::from(res.status().is_success()), Ordering::SeqCst);
                res
            }
        },
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let head = "POST /batches/b1/items HTTP/1.1\r\nhost: x\r\ncontent-type: application/x-ndjson\r\ntransfer-encoding: chunked\r\n\r\n";
    let lines = "1\n".repeat(20);
    let mut dies = tokio::net::TcpStream::connect(addr).await.unwrap();
    let chunk = format!("{head}{:x}\r\n{lines}\r\n", lines.len());
    dies.write_all(chunk.as_bytes()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    drop(dies);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(app.sizes(), [10, 10]);
    assert_eq!(sealed.load(Ordering::SeqCst), 0);

    // The same body, whole this time.
    let mut whole = tokio::net::TcpStream::connect(addr).await.unwrap();
    let chunk = format!("{chunk}0\r\n\r\n");
    whole.write_all(chunk.as_bytes()).await.unwrap();
    let mut answer = vec![0; 4096];
    let n = whole.read(&mut answer).await.unwrap();
    assert!(String::from_utf8_lossy(&answer[..n]).starts_with("HTTP/1.1 200"));
    assert_eq!(sealed.load(Ordering::SeqCst), 1);
}

fn upload(more: &Value) -> Router {
    let mut http = json!({ "method": "POST", "path": "/v1/traces" });
    http.as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    let wf: Workflow = serde_json::from_value(json!({
        "name": "traces", "trigger": { "http": http },
        "steps": [{ "name": "s", "node": "data/map@1", "inputs": { "got": "${request.rawBase64}" } }],
        "result": "${s}"
    }))
    .unwrap();
    let (engine, _) = EngineBuilder::new()
        .workflow("workflows/traces@1", wf.clone())
        .build()
        .unwrap();
    router("workflows/traces@1", &wf, engine)
}

#[tokio::test]
async fn a_binary_body_reaches_the_run_byte_for_byte() {
    let protobuf = vec![0x0a, 0xff, 0x00, 0xfe, 0x80];
    let app = upload(&json!({}));
    let (status, out) = send(
        &app,
        "/v1/traces",
        "application/x-protobuf",
        protobuf.into(),
    )
    .await;
    assert_eq!((status, out), (200, json!({ "got": "Cv8A/oA=" })));
}

#[tokio::test]
async fn a_route_takes_its_max_body_bytes_and_not_one_more() {
    let app = upload(&json!({ "maxBodyBytes": 5 }));
    let at = |n: usize| {
        let app = app.clone();
        async move { send(&app, "/v1/traces", "x/y", vec![0xff; n].into()).await }
    };
    assert_eq!(at(5).await.0, 200);
    let (status, out) = at(6).await;
    assert_eq!((status, &out["error"]), (413, &json!("payload_too_large")));
    // Without a declared length the bytes are counted as they come.
    let pieces = futures::stream::iter(0..6).map(|_| Ok::<_, std::io::Error>(vec![1_u8]));
    let (status, _) = send(&app, "/v1/traces", "x/y", Body::from_stream(pieces)).await;
    assert_eq!(status, 413);
    let default = upload(&json!({}));
    let big = vec![0_u8; 10 * 1024 * 1024 + 1];
    assert_eq!(send(&default, "/v1/traces", "x/y", big.into()).await.0, 413);
}

/// BLOK-312: a body sent in gzip is the body it holds, for the run and for every limit.
#[tokio::test]
async fn a_gzip_body_is_expanded_before_the_route_sees_it() {
    let route = upload(&json!({ "maxBodyBytes": 1000 }));
    let (path, kind) = ("/v1/traces", "application/x-protobuf");
    let (status, out) = send_gzip(&route, path, kind, &[0x0a, 0xff, 0x00, 0xfe, 0x80]).await;
    assert_eq!((status, out), (200, json!({ "got": "Cv8A/oA=" })));
    // A few KB that expand to 20 MB stop at the route's limit.
    let (status, out) = send_gzip(&route, path, kind, &vec![0; 20 * 1024 * 1024]).await;
    assert_eq!((status, &out["error"]), (413, &json!("payload_too_large")));
    let broken = Request::post(path)
        .header("content-type", kind)
        .header("content-encoding", "gzip")
        .body(Body::from("not gzip"))
        .unwrap();
    let (status, out) = receive(&route, broken).await;
    assert_eq!((status, &out["error"]), (400, &json!("invalid_request")));

    let app = app(&json!({}), Duration::ZERO);
    let lines = "{\"n\":1}\n".repeat(25);
    let sent = send_gzip(
        &app.router,
        "/batches/b1/items",
        "application/x-ndjson",
        lines.as_bytes(),
    );
    let (status, totals) = sent.await;
    assert_eq!((status, &totals["lines"]), (200, &json!(25)));
    assert_eq!(app.sizes(), [10, 10, 5]);
}

#[tokio::test]
async fn a_route_answers_with_any_bytes_and_never_with_some_of_them() {
    let wf: Workflow = serde_json::from_value(json!({
        "name": "echo", "trigger": { "http": { "method": "POST", "path": "/echo" } },
        "steps": [{ "name": "s", "node": "data/map@1", "inputs": { "got": "${request.rawBase64}", "bytes": "${request.query.bytes}" } }],
        "result": { "$http": { "status": 201, "headers": { "content-type": "application/protobuf" },
            "rawBase64": "${s.got}${s.bytes}" } }
    }))
    .unwrap();
    let (engine, _) = EngineBuilder::new()
        .workflow("workflows/echo@1", wf.clone())
        .build()
        .unwrap();
    let app = router("workflows/echo@1", &wf, engine);
    let every: Vec<u8> = (0..=255).collect();
    let ask = |uri: &str| {
        let req = Request::post(uri).body(Body::from(every.clone())).unwrap();
        app.clone().oneshot(req)
    };
    let res = ask("/echo?bytes=").await.unwrap();
    assert_eq!(res.status(), 201);
    assert_eq!(res.headers()["content-type"], "application/protobuf");
    assert_eq!(to_bytes(res.into_body(), 999).await.unwrap(), every);
    let res = ask("/echo?bytes=!").await.unwrap();
    assert_eq!(res.status(), 500);
    let body: Value =
        serde_json::from_slice(&to_bytes(res.into_body(), 999).await.unwrap()).unwrap();
    assert_eq!(body["error"], "invalid_output");
}
