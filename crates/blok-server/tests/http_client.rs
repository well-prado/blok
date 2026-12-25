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
        headers: vec![],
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
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let client = ReqwestHttpClient::new();
    let not_sent = client
        .send(call(format!("http://127.0.0.1:{port}/"), 2_000))
        .await;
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
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let base = serve().await;
    let mut bounced = call(format!("{base}/bounce"), 2_000);
    bounced.query = vec![("to".to_owned(), format!("http://127.0.0.1:{port}/"))];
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
