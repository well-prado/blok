//! BLOK-297: a route with `cors` answers a browser's `OPTIONS` with no run and no sign-in, and
//! every answer of its own, a refusal too, lets the page that called read it. A route without it
//! behaves as before.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request};
use blok_domain::{Principal, Workflow};
use blok_engine::EngineBuilder;
use blok_http::{Authenticator, HttpRequest, http_binding};
use blok_triggers::{AxumHttpConfig, build_http_router};
use serde_json::{Value, json};
use tower::ServiceExt;

struct KnownToken;

#[async_trait]
impl Authenticator for KnownToken {
    async fn authenticate(&self, req: &HttpRequest) -> Option<Principal> {
        let known = ["authorization", "cookie"]
            .iter()
            .filter_map(|name| req.headers.get(*name)?.first())
            .any(|value| value == "Bearer t" || value == "blok_session=t");
        known.then(|| serde_json::from_value(json!({ "subject": "ana" })).unwrap())
    }
}

const PAGE: &str = "https://app.example.com";

/// `GET /runs/:id` and `POST /runs/:id` with `cors`, `DELETE /runs/:run` and `GET /own` without.
fn app(cors: &Value) -> Router {
    let route = |method: &str, path: &str, cors: Option<&Value>| {
        let mut http = json!({ "method": method, "path": path, "auth": { "mode": "required" },
            "errors": { "not_found": 404 }, "rateLimit": { "limit": 3, "per": "1h" }, "maxBodyBytes": 40,
            "body": { "type": "object", "properties": { "n": { "type": "integer" } } } });
        if let Some(cors) = cors {
            http["cors"] = cors.clone();
        }
        json!({ "name": "r", "trigger": { "http": http },
            "steps": [{ "fail": "not_found", "message": "No such run", "if": "${request.query.gone} == \"1\"" }],
            "result": { "ok": true }, "response": { "headers": { "x-total": "7" } } })
    };
    let routes = [
        route("GET", "/runs/:id", Some(cors)),
        route("POST", "/runs/:id", Some(cors)),
        route("DELETE", "/runs/:run", None),
        route("GET", "/own", None),
    ];
    let mut engine = EngineBuilder::new();
    let mut bindings = Vec::new();
    for (i, wf) in routes.into_iter().enumerate() {
        let id = format!("workflows/r{i}@1");
        let wf: Workflow = serde_json::from_value(wf).unwrap();
        bindings.extend(http_binding(&id, &wf, &BTreeMap::new()).unwrap());
        engine = engine.workflow(id, wf);
    }
    let config = AxumHttpConfig {
        authenticator: Some(Arc::new(KnownToken)),
        ..AxumHttpConfig::default()
    };
    build_http_router(bindings, &Arc::new(engine.build().unwrap().0), &config)
}

async fn send(app: &Router, call: &str, headers: &[(&str, &str)], body: &str) -> (u16, HeaderMap) {
    let (method, uri) = call.split_once(' ').unwrap();
    let mut req = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let req = req.body(Body::from(body.to_owned())).unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    (res.status().as_u16(), res.headers().clone())
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).map(|value| value.to_str().unwrap())
}

const ORIGIN: &str = "access-control-allow-origin";

#[tokio::test]
async fn options_is_answered_with_no_sign_in() {
    let any = app(&json!({ "origins": ["*"] }));
    let ask = |method| {
        [
            ("origin", PAGE),
            ("access-control-request-method", method),
            ("access-control-request-headers", "authorization,x-run"),
        ]
    };
    for path in ["OPTIONS /runs/7", "OPTIONS /runs/7/"] {
        let (status, got) = send(&any, path, &ask("POST"), "").await;
        assert_eq!(status, 204);
        assert_eq!(header(&got, ORIGIN), Some("*"));
        assert_eq!(header(&got, "access-control-allow-methods"), Some("POST"));
        assert_eq!(
            header(&got, "access-control-allow-headers"),
            Some("authorization,x-run")
        );
        assert_eq!(header(&got, "access-control-max-age"), Some("300"));
        assert_eq!(header(&got, "access-control-allow-credentials"), None);
    }
    // The path's other route has no `cors`, so a page may not call it.
    let (_, got) = send(&any, "OPTIONS /runs/7", &ask("DELETE"), "").await;
    assert_eq!(header(&got, ORIGIN), None);
    let (status, _) = send(&any, "OPTIONS /own", &ask("GET"), "").await;
    assert_eq!(status, 405);
}

#[tokio::test]
async fn a_page_reads_every_answer_even_a_refusal() {
    let any = app(&json!({ "origins": ["*"], "expose": ["x-total", "retry-after"] }));
    let signed = [("origin", PAGE), ("authorization", "Bearer t")];
    let long = format!("{{\"n\": {}}}", "1".repeat(60));
    for (call, headers, body, want) in [
        ("GET /runs/7", &signed[..], "", 200),
        ("GET /runs/7?gone=1", &signed[..], "", 404),
        ("GET /runs/7", &signed[..1], "", 401),
        ("POST /runs/7", &signed[..], "{\"n\":\"x\"}", 422),
        ("POST /runs/7", &signed[..], &long, 413),
        ("GET /runs/7", &signed[..], "", 200),
        ("GET /runs/7", &signed[..], "", 429),
    ] {
        let (status, got) = send(&any, call, headers, body).await;
        assert_eq!(status, want, "{call}");
        assert_eq!(header(&got, ORIGIN), Some("*"), "{call} {want}");
        let exposed = header(&got, "access-control-expose-headers");
        assert_eq!(exposed, Some("x-total, retry-after"));
    }
    let (_, own) = send(&any, "GET /own", &signed, "").await;
    assert!(!own.keys().any(|name| name.as_str().starts_with("access-")));
}

#[tokio::test]
async fn only_the_sites_named_may_read() {
    let one = app(&json!({ "origins": [PAGE], "headers": ["authorization"], "maxAge": 60 }));
    let from = |origin| [("origin", origin), ("authorization", "Bearer t")];
    let (_, got) = send(&one, "GET /runs/7", &from(PAGE), "").await;
    assert_eq!(header(&got, ORIGIN), Some(PAGE));
    assert_eq!(header(&got, "vary"), Some("Origin"));
    let (_, got) = send(&one, "GET /runs/7", &from("https://evil.example"), "").await;
    assert_eq!(header(&got, ORIGIN), None);
    // A cache must not give this answer to the page that may read it.
    assert_eq!(header(&got, "vary"), Some("Origin"));
    let ask = [("origin", PAGE), ("access-control-request-method", "GET")];
    let (_, got) = send(&one, "OPTIONS /runs/7", &ask, "").await;
    assert_eq!(
        header(&got, "access-control-allow-headers"),
        Some("authorization")
    );
    assert_eq!(header(&got, "access-control-max-age"), Some("60"));
}

#[tokio::test]
async fn a_write_that_signs_in_with_the_cookie_is_still_refused() {
    let any = app(&json!({ "origins": ["*"] }));
    let cookie = [
        ("origin", PAGE),
        ("host", "api.example.com"),
        ("cookie", "blok_session=t"),
    ];
    let (status, _) = send(&any, "POST /runs/7", &cookie, "{}").await;
    assert_eq!(status, 403);
}
