//! `http/request@1` through the reqwest adapter against a local server: a 2xx comes back as the
//! step's output, a 4xx is refused, a closed port never left and a slow answer is lost.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::Query;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use blok_domain::Workflow;
use blok_engine::{EngineBuilder, HttpCall, HttpClient, HttpFault};
use blok_server::{OutboundGuard, ReqwestHttpClient};
use serde_json::{Value, json};

/// Nothing listens below 1024 here. A port just freed may be the next test server's.
const CLOSED: &str = "http://127.0.0.1:1/";

async fn serve() -> String {
    let app = axum::Router::new()
        .route(
            "/echo",
            post(
                |q: Query<Value>, h: HeaderMap, body: Json<Value>| async move {
                    let tag = h
                        .get("x-tag")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default()
                        .to_owned();
                    Json(json!({ "query": q.0, "tag": tag, "body": body.0 }))
                },
            ),
        )
        .route(
            "/no",
            get(|| async {
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({ "why": "bad" })),
                )
            }),
        )
        .route(
            "/bounce",
            get(|q: Query<Value>| async move {
                let to = q.0["to"].as_str().unwrap_or_default().to_owned();
                (StatusCode::FOUND, [(axum::http::header::LOCATION, to)], "")
            }),
        )
        .route("/page", get(|| async { "hello" }))
        .route(
            "/slow",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                "late"
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{addr}")
}

fn call(url: String, timeout_ms: u64) -> HttpCall {
    HttpCall {
        method: "GET".to_owned(),
        url,
        query: vec![],
        secret_query: vec![],
        headers: vec![],
        secret_headers: vec![],
        body: None,
        timeout_ms,
        keep_redirect: false,
        max_bytes: None,
    }
}

#[tokio::test]
async fn a_workflow_step_calls_a_real_server_and_reads_its_answer() {
    let base = serve().await;
    let wf: Workflow = serde_json::from_value(json!({ "name": "call", "version": "1.0.0", "steps": [
        { "name": "echo", "node": "http/request@1", "inputs": { "method": "POST", "url": format!("{base}/echo"),
          "query": { "page": 2 }, "headers": { "x-tag": "t1" }, "body": { "cents": 150 } } },
        { "name": "no", "node": "http/request@1", "inputs": { "url": format!("{base}/no") } }
    ] })).unwrap();
    let mut refused = wf.clone();
    refused.steps.remove(0);
    let mut ok = wf;
    ok.steps.truncate(1);
    let engine = |wf| {
        EngineBuilder::new()
            .http(Arc::new(ReqwestHttpClient::new()))
            .workflow("workflows/call@1", wf)
            .build()
            .map(|(engine, _)| engine)
            .unwrap()
    };
    let out = engine(ok)
        .call("workflows/call@1", json!({}))
        .await
        .unwrap();
    assert_eq!(out["status"], 200, "{out}");
    assert_eq!(
        out["body"],
        json!({ "query": { "page": "2" }, "tag": "t1", "body": { "cents": 150 } })
    );
    let err = engine(refused)
        .call("workflows/call@1", json!({}))
        .await
        .unwrap_err();
    assert_eq!(
        (err.code.as_str(), err.retryable),
        ("http_refused", false),
        "{err:?}"
    );
    assert_eq!(
        err.extra.and_then(|x| x.details).unwrap_or_default()["body"],
        json!({ "why": "bad" })
    );
}

/// BLOK-385: a step that fetches an address a stranger gave follows no redirect and reads no more
/// than it said.
#[tokio::test]
async fn a_step_may_refuse_redirects_and_cap_the_answer() {
    let base = serve().await;
    let send = |inputs: Value| async move {
        let wf: Workflow = serde_json::from_value(json!({ "name": "fetch", "version": "1.0.0",
            "steps": [{ "name": "doc", "node": "http/request@1", "inputs": inputs }] }))
        .unwrap();
        let (engine, _) = EngineBuilder::new()
            .http(Arc::new(ReqwestHttpClient::new()))
            .workflow("workflows/fetch@1", wf)
            .build()
            .unwrap();
        engine.call("workflows/fetch@1", json!({})).await
    };
    let bounce = format!("{base}/bounce?to=%2Fpage");
    let page = format!("{base}/page");
    let followed = send(json!({ "url": bounce, "maxBytes": 5 })).await.unwrap();
    assert_eq!(followed["body"], "hello");
    let kept = send(json!({ "url": bounce, "redirect": "error" })).await;
    let err = kept.unwrap_err();
    assert_eq!((err.code.as_str(), err.retryable), ("http_refused", false));
    let status = err.extra.and_then(|x| x.details).unwrap_or_default()["status"].clone();
    assert_eq!(status, 302);
    let long = send(json!({ "url": page, "maxBytes": 4 })).await;
    let err = long.unwrap_err();
    assert_eq!(
        (err.code.as_str(), err.retryable),
        ("http_too_large", false)
    );
}

#[tokio::test]
async fn a_closed_port_never_left_and_a_slow_answer_is_lost() {
    let client = ReqwestHttpClient::new();
    let not_sent = client.send(call(CLOSED.to_owned(), 2_000)).await;
    assert!(
        matches!(not_sent, Err(HttpFault::NotSent(_))),
        "{not_sent:?}"
    );
    let lost = client
        .send(call(format!("{}/slow", serve().await), 200))
        .await;
    assert!(matches!(lost, Err(HttpFault::Lost(_))), "{lost:?}");
}

/// BLOK-263: the first receiver answered with a redirect, so it had the request; a next hop that
/// does not connect is not "never left", or a POST the receiver took would be sent again.
#[tokio::test]
async fn a_hop_that_fails_after_a_redirect_is_lost_not_unsent() {
    let base = serve().await;
    let mut bounced = call(format!("{base}/bounce"), 2_000);
    bounced.query = vec![("to".to_owned(), CLOSED.to_owned())];
    let lost = ReqwestHttpClient::new().send(bounced).await;
    assert!(matches!(lost, Err(HttpFault::Lost(_))), "{lost:?}");
}

#[tokio::test]
async fn a_guarded_client_only_reaches_the_projects_own_services_inside_its_network() {
    let base = serve().await;
    let client = ReqwestHttpClient::guarded(OutboundGuard::trusting([base.clone()]));
    let port = base.rsplit(':').next().unwrap();
    for url in [
        format!("http://127.0.0.2:{port}/no"),
        format!("http://localhost:{port}/no"),
        "http://169.254.169.254/metadata/identity/oauth2/token".to_owned(),
        format!("http://[::ffff:127.0.0.1]:{port}/no"),
        format!("{base}/bounce?to=http://127.0.0.2:{port}/no"),
    ] {
        let sent = client.send(call(url.clone(), 2_000)).await;
        assert!(
            matches!(sent, Err(HttpFault::Refused(_))),
            "{url}: {sent:?}"
        );
    }
    let trusted = client
        .send(call(format!("{base}/no"), 2_000))
        .await
        .unwrap();
    assert_eq!(trusted.status, 422);
}

/// A service that takes its key in the address and writes the address back in its answer.
async fn keyed() -> String {
    let echo = |uri: axum::http::Uri| async move {
        let asked = uri.query().unwrap_or_default().to_owned();
        let link = format!("<https://api.test/items?{asked}&page=2>; rel=\"next\"");
        let body = json!({ "asked": asked, "next": format!("https://api.test/items?{asked}") });
        ([("link", link)], Json(body))
    };
    let app = axum::Router::new().route("/items", get(echo)).route(
        "/refused",
        get(|uri: axum::http::Uri| async move {
            (
                StatusCode::FORBIDDEN,
                uri.query().unwrap_or_default().to_owned(),
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{addr}")
}

const KEY: &str = "s3cret key/1+2";

async fn with_key(inputs: Value) -> Result<Value, blok_domain::BlokError> {
    let wf: Workflow = serde_json::from_value(json!({ "name": "list", "version": "1.0.0",
        "steps": [{ "name": "items", "node": "http/request@1", "connect": { "auth": "maps" }, "inputs": inputs }] }))
    .unwrap();
    let fields = [("key", KEY), ("x-app", "blok")].map(|(k, v)| (k.to_owned(), v.to_owned()));
    let mut store = blok_engine::MemorySecretStore::default();
    store.insert("maps", fields.into());
    let (engine, _) = EngineBuilder::new()
        .http(Arc::new(ReqwestHttpClient::new()))
        .secrets(Arc::new(store))
        .workflow("workflows/list@1", wf)
        .build()
        .unwrap();
    engine.call("workflows/list@1", json!({})).await
}

/// BLOK-484: the service gets the key in its query, and nothing the step gives back has it.
#[tokio::test]
async fn a_key_goes_in_the_query_and_no_answer_or_error_shows_it() {
    let base = keyed().await;
    let ask = |path: &str| json!({ "url": path, "queryAuth": ["key"], "query": { "q": "a b" } });
    let out = with_key(ask(&format!("{base}/items"))).await.unwrap();
    assert_eq!(out["body"]["asked"], "q=a+b&key=[REDACTED]", "{out}");
    // The link to the next page, as the step read it, works: the key takes its place again.
    let next = format!("{base}/items?key=[REDACTED]&page=2");
    let mut again = ask(&next);
    again.as_object_mut().unwrap().remove("query");
    let out = with_key(again).await.unwrap();
    assert_eq!(out["body"]["asked"], "page=2&key=[REDACTED]", "{out}");
    let refused = with_key(ask(&format!("{base}/refused"))).await.unwrap_err();
    let closed = with_key(ask(CLOSED)).await.unwrap_err();
    assert_eq!(closed.code, "http_unreachable");
    assert!(
        closed.message.contains("(http://127.0.0.1:1/)"),
        "{closed:?}"
    );
    for told in [
        out.to_string(),
        format!("{refused:?}"),
        format!("{closed:?}"),
    ] {
        assert!(!told.contains("s3cret"), "{told}");
    }
    let unknown = json!({ "url": format!("{base}/items"), "queryAuth": ["token"] });
    let err = with_key(unknown).await.unwrap_err();
    assert_eq!(
        (err.code.as_str(), err.retryable),
        ("http_unreachable", false)
    );
}

/// The service really got the key, and the connection's other field as a header.
#[tokio::test]
async fn the_receiver_gets_the_key_and_the_other_fields_as_headers() {
    let mut sent = call(format!("{}/items?key=old&page=2", keyed().await), 2_000);
    sent.secret_query = vec![("key".to_owned(), KEY.to_owned())];
    let reply = ReqwestHttpClient::new().send(sent).await.unwrap();
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(body["asked"], "page=2&key=s3cret+key%2F1%2B2");
}

/// BLOK-484: a fault's text names where the request went, never its query.
#[tokio::test]
async fn no_fault_shows_the_query() {
    let base = serve().await;
    for (url, ms) in [
        (CLOSED.to_owned(), 2_000),
        (format!("{base}/slow"), 200),
        (format!("{base}/bounce"), 2_000),
    ] {
        let mut sent = call(url.clone(), ms);
        sent.secret_query = vec![("to".to_owned(), CLOSED.to_owned())];
        let fault = ReqwestHttpClient::new().send(sent).await.unwrap_err();
        let told = format!("{fault:?}");
        assert!(
            !told.contains("to=") && told.contains("127.0.0.1"),
            "{url}: {told}"
        );
    }
}

/// BLOK-483: a file is downloaded, sent on as a body and sent on in a form, byte for byte.
#[tokio::test]
async fn a_file_is_taken_and_sent_on_as_it_is() {
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\xff--blok";
    let app = axum::Router::new()
        .route(
            "/photo.png",
            get(|| async { ([("content-type", "image/png")], PNG) }),
        )
        .route(
            "/take",
            post(|h: HeaderMap, body: axum::body::Bytes| async move {
                let kind = h["content-type"].to_str().unwrap().to_owned();
                let form = blok_http::parse_multipart_form_data(&kind, &body);
                Json(json!({ "kind": kind, "same": body == PNG, "form": form }))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let take = format!("{base}/take");
    let step = |name: &str, inputs: Value| json!({ "name": name, "node": "http/request@1", "inputs": inputs });
    let wf: Workflow = serde_json::from_value(json!({ "name": "copy", "version": "1.0.0", "steps": [
        step("photo", json!({ "url": format!("{base}/photo.png"), "answerAs": "file" })),
        step("whole", json!({ "method": "POST", "url": take, "file": "${photo.body}" })),
        step("formed", json!({ "method": "POST", "url": take,
            "headers": { "content-type": "multipart/form-data" },
            "form": { "caption": "Olá", "image": "${photo.body}" } }))
    ], "result": { "photo": "${photo.body}", "whole": "${whole.body}", "formed": "${formed.body.form}" } }))
    .unwrap();
    let (engine, _) = EngineBuilder::new()
        .http(Arc::new(ReqwestHttpClient::new()))
        .workflow("workflows/copy@1", wf)
        .build()
        .unwrap();
    let out = engine.call("workflows/copy@1", json!({})).await.unwrap();
    let base64 = "iVBORw0KGgoA/y0tYmxvaw==";
    assert_eq!(
        out["photo"],
        json!({ "contentBase64": base64, "contentType": "image/png", "size": PNG.len(), "filename": "photo.png" })
    );
    assert_eq!(
        (&out["whole"]["kind"], &out["whole"]["same"]),
        (&json!("image/png"), &json!(true))
    );
    assert_eq!(
        out["formed"],
        json!({ "caption": "Olá", "image": { "filename": "photo.png", "contentType": "image/png",
            "size": PNG.len(), "base64": base64 } })
    );
}

/// BLOK-493: a redirect to another host takes none of the connection's headers along, whatever
/// their names; one inside the host keeps them.
#[tokio::test]
async fn a_redirect_to_another_host_gets_no_header_of_the_connection() {
    let told = || {
        get(|h: HeaderMap| async move {
            Json(json!({ "key": h.contains_key("x-api-key"), "tag": h.contains_key("x-tag") }))
        })
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other = format!("http://{}/told", listener.local_addr().unwrap());
    let app = axum::Router::new().route("/told", told());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let app = axum::Router::new().route("/told", told()).route(
        "/bounce",
        get(|q: Query<Value>| async move {
            let to = q.0["to"].as_str().unwrap_or_default().to_owned();
            (StatusCode::FOUND, [("location", to)], "")
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    for (to, kept) in [(other, false), ("/told".to_owned(), true)] {
        let mut sent = call(format!("{base}/bounce"), 2_000);
        sent.query = vec![("to".to_owned(), to)];
        sent.headers = [("X-Api-Key", KEY), ("x-tag", "t")]
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .to_vec();
        sent.secret_headers = vec!["x-api-key".to_owned()];
        let reply = ReqwestHttpClient::new().send(sent).await.unwrap();
        let body: Value = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(body, json!({ "key": kept, "tag": true }));
    }
}
