//! `serve --studio`: Studio reads every run, signals and resumes them, so a valid token is not
//! enough. Only a token with the scope `blok:studio` gets in; an app's own `admin` role does not.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use blok_domain::Principal;
use blok_engine::{EngineBuilder, RunJournal, TraceStore};
use blok_http::{Authenticator, HttpRequest};
use blok_server::{BlokServerBuilder, ServerConfig};
use blok_store_memory::MemoryStore;
use tower::ServiceExt;

/// `Bearer customer` is an app user with the app's `admin` role; `Bearer operator` holds the scope.
struct Tokens;

#[async_trait]
impl Authenticator for Tokens {
    async fn authenticate(&self, req: &HttpRequest) -> Option<Principal> {
        let (roles, scopes) = match req.headers.get("authorization")?.first()? {
            "Bearer customer" => (vec!["admin".to_owned()], vec!["orders:read".to_owned()]),
            "Bearer operator" => (vec![], vec!["blok:studio".to_owned()]),
            _ => return None,
        };
        Some(Principal {
            subject: "usr_1".to_owned(),
            tenant_id: None,
            roles,
            scopes,
            claims: BTreeMap::new(),
        })
    }
}

#[tokio::test]
async fn only_a_token_with_the_studio_scope_reads_runs() {
    let store = Arc::new(MemoryStore::new());
    let (engine, shapes) = EngineBuilder::new().build().unwrap();
    let app = BlokServerBuilder::new(Arc::new(engine), vec![], shapes)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .trace_store(store as Arc<dyn TraceStore>)
        .config(ServerConfig {
            studio_require_auth: true,
            enforce_runtime_readiness: false,
            ..ServerConfig::default()
        })
        .authenticator(Arc::new(Tokens))
        .build()
        .unwrap()
        .into_router();
    for (token, expected) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some("Bearer customer"), StatusCode::FORBIDDEN),
        (Some("Bearer operator"), StatusCode::OK),
    ] {
        let mut req = Request::builder().uri("/__blok/api/runs");
        if let Some(token) = token {
            req = req.header("authorization", token);
        }
        let res = app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), expected, "{token:?}");
    }
}

/// `serve`: `/metrics` and `/openapi.json` map the whole app, so they answer only an operator
/// (`blok:studio`) or, for `/metrics`, the scraper's `BLOK_METRICS_TOKEN`; every response gets
/// the default security headers.
#[tokio::test]
async fn operator_endpoints_need_an_operator_or_the_scrape_token() {
    let store = Arc::new(MemoryStore::new());
    let (engine, shapes) = EngineBuilder::new().build().unwrap();
    let app = BlokServerBuilder::new(Arc::new(engine), vec![], shapes)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .trace_store(store as Arc<dyn TraceStore>)
        .metrics_registry(Arc::new(
            blok_server::metrics::PrometheusMetricsRegistry::new("test"),
        ))
        .config(ServerConfig {
            studio_require_auth: true,
            enforce_runtime_readiness: false,
            operator_endpoints_require_auth: true,
            metrics_token: Some(blok_server::operator::Secret("scrape-me".to_owned())),
            security_headers: true,
            ..ServerConfig::default()
        })
        .authenticator(Arc::new(Tokens))
        .build()
        .unwrap()
        .into_router();
    for (path, token, expected) in [
        ("/openapi.json", None, StatusCode::UNAUTHORIZED),
        (
            "/openapi.json",
            Some("Bearer customer"),
            StatusCode::FORBIDDEN,
        ),
        (
            "/openapi.json",
            Some("Bearer scrape-me"),
            StatusCode::UNAUTHORIZED,
        ),
        ("/openapi.json", Some("Bearer operator"), StatusCode::OK),
        ("/metrics", None, StatusCode::UNAUTHORIZED),
        (
            "/metrics",
            Some("Bearer scrape-mf"),
            StatusCode::UNAUTHORIZED,
        ),
        ("/metrics", Some("Bearer scrape-me"), StatusCode::OK),
        ("/metrics", Some("Bearer operator"), StatusCode::OK),
        ("/health", None, StatusCode::OK),
    ] {
        let mut req = Request::builder().uri(path);
        if let Some(token) = token {
            req = req.header("authorization", token);
        }
        let res = app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), expected, "{path} {token:?}");
        assert_eq!(res.headers()["x-content-type-options"], "nosniff", "{path}");
        assert_eq!(
            res.headers()["strict-transport-security"],
            "max-age=31536000",
            "{path}"
        );
    }
}

/// `BLOK_DEPLOY_ID`: every response names the deploy, a refusal and a missing page too.
#[tokio::test]
async fn every_response_names_its_deploy() {
    let app = |id: Option<&str>| {
        let (engine, shapes) = EngineBuilder::new().build().unwrap();
        BlokServerBuilder::new(Arc::new(engine), vec![], shapes)
            .config(ServerConfig {
                enforce_runtime_readiness: false,
                origin_secret: Some(blok_server::operator::Secret("edge".to_owned())),
                deploy_id: id.map(str::to_owned),
                ..ServerConfig::default()
            })
            .build()
            .unwrap()
            .into_router()
    };
    for (id, path, status, expected) in [
        (Some("dep_7"), "/health", StatusCode::OK, Some("dep_7")),
        (Some("dep_7"), "/no", StatusCode::FORBIDDEN, Some("dep_7")),
        (Some("dep 7\n"), "/health", StatusCode::OK, None),
        (None, "/health", StatusCode::OK, None),
    ] {
        let req = Request::builder().uri(path).body(Body::empty()).unwrap();
        let res = app(id).oneshot(req).await.unwrap();
        assert_eq!(res.status(), status, "{id:?} {path}");
        let named = res.headers().get("x-blok-deploy");
        assert_eq!(named.map(|v| v.to_str().unwrap()), expected, "{path}");
    }
}

fn app_behind_an_edge(current: Option<&str>, next: Option<&str>) -> axum::Router {
    let secret = |s: &str| blok_server::operator::Secret(s.to_owned());
    let store = Arc::new(MemoryStore::new());
    let (engine, shapes) = EngineBuilder::new().build().unwrap();
    BlokServerBuilder::new(Arc::new(engine), vec![], shapes)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .trace_store(store as Arc<dyn TraceStore>)
        .metrics_registry(Arc::new(
            blok_server::metrics::PrometheusMetricsRegistry::new("test"),
        ))
        .config(ServerConfig {
            enforce_runtime_readiness: false,
            public_openapi: true,
            origin_secret: current.map(secret),
            origin_secret_next: next.map(secret),
            security_headers: true,
            ..ServerConfig::default()
        })
        .build()
        .unwrap()
        .into_router()
}

async fn origin_status(app: &axum::Router, header: Option<&str>) -> StatusCode {
    let mut req = Request::builder().uri("/openapi.json");
    if let Some(value) = header {
        req = req.header(blok_server::operator::ORIGIN_HEADER, value);
    }
    let req = req.body(Body::empty()).unwrap();
    app.clone().oneshot(req).await.unwrap().status()
}

#[tokio::test]
async fn while_the_edge_secret_is_rotated_the_next_one_passes_too() {
    let (ok, no) = (StatusCode::OK, StatusCode::FORBIDDEN);
    let rotating = app_behind_an_edge(Some("old"), Some("new"));
    let done = app_behind_an_edge(Some("new"), None);
    for (header, during, after) in [
        (Some("old"), ok, no),
        (Some("new"), ok, ok),
        (Some("other"), no, no),
        (Some(""), no, no),
        (None, no, no),
    ] {
        assert_eq!(origin_status(&rotating, header).await, during, "{header:?}");
        assert_eq!(origin_status(&done, header).await, after, "{header:?}");
    }
    // An empty next secret is no secret, and a next one alone does not lock the app.
    let empty = app_behind_an_edge(Some("old"), Some(""));
    assert_eq!(origin_status(&empty, Some("")).await, no);
    let alone = app_behind_an_edge(None, Some("new"));
    assert_eq!(origin_status(&alone, None).await, ok);
}

#[tokio::test]
async fn behind_an_edge_only_requests_with_its_secret_header_pass() {
    let app = app_behind_an_edge(Some("edge-secret"), None);
    for (path, header, expected) in [
        ("/openapi.json", None, StatusCode::FORBIDDEN),
        ("/openapi.json", Some("edge-secreT"), StatusCode::FORBIDDEN),
        ("/openapi.json", Some(""), StatusCode::FORBIDDEN),
        ("/openapi.json", Some("edge-secret"), StatusCode::OK),
        // Probes and the in-network scraper come without it.
        ("/health", None, StatusCode::OK),
        ("/metrics", None, StatusCode::OK),
    ] {
        let mut req = Request::builder().uri(path);
        if let Some(value) = header {
            req = req.header(blok_server::operator::ORIGIN_HEADER, value);
        }
        let res = app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), expected, "{path} {header:?}");
        // A refusal carries the security headers too.
        assert_eq!(res.headers()["x-content-type-options"], "nosniff", "{path}");
    }
}

#[tokio::test]
async fn another_sites_page_cannot_write_to_studio_with_the_browsers_cookie() {
    let store = Arc::new(MemoryStore::new());
    let (engine, shapes) = EngineBuilder::new().build().unwrap();
    let app = BlokServerBuilder::new(Arc::new(engine), vec![], shapes)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .trace_store(store as Arc<dyn TraceStore>)
        .config(ServerConfig {
            studio_require_auth: true,
            enforce_runtime_readiness: false,
            ..ServerConfig::default()
        })
        .authenticator(Arc::new(Tokens))
        .build()
        .unwrap()
        .into_router();
    let req = Request::builder()
        .method("POST")
        .uri("/__blok/api/runs/run_1/signals/go")
        .header("cookie", "blok_session=t")
        .header("sec-fetch-site", "same-site")
        .body(Body::empty())
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
}

fn protected_app(secret: &str) -> axum::Router {
    let store = Arc::new(MemoryStore::new());
    let (engine, shapes) = EngineBuilder::new().build().unwrap();
    BlokServerBuilder::new(Arc::new(engine), vec![], shapes)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .trace_store(store as Arc<dyn TraceStore>)
        .config(ServerConfig {
            enforce_runtime_readiness: false,
            public_openapi: true,
            protection: blok_server::protection::Protection::from_values(
                Some("ca-shop---*".to_owned()),
                Some(secret.to_owned()),
            ),
            ..ServerConfig::default()
        })
        .build()
        .unwrap()
        .into_router()
}

#[tokio::test]
async fn a_deploy_url_needs_the_bypass_while_production_stays_public() {
    let secret = "0123456789abcdef-bypass";
    let app = protected_app(secret);
    let label = "ca-shop---d7.blue.example.io";
    let get = |host: &str, path: &str, header: Option<(&str, String)>| {
        let mut req = Request::builder().uri(path).header("host", host);
        if let Some((name, value)) = header {
            req = req.header(name, value);
        }
        req.body(Body::empty()).unwrap()
    };
    let call = |req| app.clone().oneshot(req);

    let res = call(get("ca-shop.blue.example.io", "/openapi.json", None))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert!(!res.headers().contains_key("x-robots-tag"));

    let res = call(get(label, "/openapi.json", None)).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(res.headers()["x-robots-tag"], "noindex");
    assert_eq!(
        call(get(label, "/health", None)).await.unwrap().status(),
        StatusCode::OK
    );

    let bypass = Some((blok_server::protection::BYPASS, secret.to_owned()));
    let res = call(get(label, "/openapi.json", bypass)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["x-robots-tag"], "noindex");

    let token = blok_server::protection::sign(secret, 4_000_000_000);
    let res = call(get(
        label,
        &format!("/openapi.json?x-blok-protection-bypass={token}&a=1"),
        None,
    ))
    .await
    .unwrap();
    assert_eq!(res.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(res.headers()["location"], "/openapi.json?a=1");
    let cookie = res.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let res = call(get(label, "/openapi.json", Some(("cookie", cookie))))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    let wrong = Some((blok_server::protection::BYPASS, "nope".to_owned()));
    assert_eq!(
        call(get(label, "/openapi.json", wrong))
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
}

/// CLOUD-15: `serve` takes outside spans on `/v1/traces` only with `BLOK_OTLP_INGEST_TOKEN` or a
/// `blok:studio` token, in JSON or protobuf (gzip too), and a body past 4 MiB is refused.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn otlp_ingest_needs_its_token_or_an_operator_and_takes_json_and_protobuf() {
    let store = Arc::new(MemoryStore::new());
    let (engine, shapes) = EngineBuilder::new().build().unwrap();
    let app = BlokServerBuilder::new(Arc::new(engine), vec![], shapes)
        .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>)
        .config(ServerConfig {
            studio_require_auth: true,
            enforce_runtime_readiness: false,
            operator_endpoints_require_auth: true,
            otlp_ingest_token: Some(blok_server::operator::Secret("ingest-me".to_owned())),
            ..ServerConfig::default()
        })
        .authenticator(Arc::new(Tokens))
        .build()
        .unwrap()
        .into_router();
    let trace = "4bf92f3577b34da6a3ce929d0e0e4737";
    let body = serde_json::json!({ "resourceSpans": [{ "scopeSpans": [{ "spans": [
        { "traceId": trace, "spanId": "00f067aa0ba902b7", "name": "hop", "kind": 2,
          "startTimeUnixNano": "1", "endTimeUnixNano": "2" }
    ] }] }] })
    .to_string();
    let post =
        |path: &str, token: Option<&str>, kind: &str, encoding: Option<&str>, body: Vec<u8>| {
            let mut req = Request::post(path).header("content-type", kind);
            if let Some(token) = token {
                req = req.header("authorization", token);
            }
            if let Some(encoding) = encoding {
                req = req.header("content-encoding", encoding);
            }
            let app = app.clone();
            let req = req.body(Body::from(body)).unwrap();
            async move { app.oneshot(req).await.unwrap().status() }
        };
    let json = "application/json";
    let plain = body.clone().into_bytes();
    for (path, token, expected) in [
        ("/v1/traces", None, StatusCode::UNAUTHORIZED),
        ("/v1/traces", Some("Bearer customer"), StatusCode::FORBIDDEN),
        (
            "/v1/traces",
            Some("Bearer ingest-mf"),
            StatusCode::UNAUTHORIZED,
        ),
        ("/v1/traces", Some("Bearer ingest-me"), StatusCode::OK),
        (
            "/__blok/otlp/v1/traces",
            Some("Bearer operator"),
            StatusCode::OK,
        ),
    ] {
        let status = post(path, token, json, None, plain.clone()).await;
        assert_eq!(status, expected, "{path} {token:?}");
    }
    let token = Some("Bearer ingest-me");
    let protobuf = "application/x-protobuf";
    let official = include_bytes!("../../blok-otlp/tests/fixtures/traces.bin").to_vec();
    for (kind, body, expected) in [
        (protobuf, official, StatusCode::OK),
        (protobuf, plain.clone(), StatusCode::BAD_REQUEST),
        ("text/plain", plain, StatusCode::UNSUPPORTED_MEDIA_TYPE),
    ] {
        assert_eq!(
            post("/v1/traces", token, kind, None, body).await,
            expected,
            "{kind}"
        );
    }
    // An app that keeps no logs has no standard path for them, and says why on BLOK's own.
    let logs = b"{}".to_vec();
    assert_eq!(
        post("/v1/logs", token, json, None, logs.clone()).await,
        post("/v1/nothing", token, json, None, logs.clone()).await
    );
    assert_eq!(
        post("/__blok/otlp/v1/logs", token, json, None, logs).await,
        StatusCode::NOT_IMPLEMENTED
    );
    let gzip = {
        use std::io::Write as _;
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(body.as_bytes()).unwrap();
        enc.finish().unwrap()
    };
    assert_eq!(
        post("/v1/traces", token, json, Some("gzip"), gzip).await,
        StatusCode::OK
    );
    let huge = vec![b' '; 5 * 1024 * 1024];
    assert_eq!(
        post("/v1/traces", token, json, None, huge).await,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let kept = store.external_spans(trace, 10).await.unwrap();
    assert_eq!(kept.len(), 1, "the same span sent again is kept once");
}

/// BLOK's edge on the same machine (`blok.json` `"edge"`) forwards from loopback: that is not a
/// local caller, or the edge would open the lock to everyone.
#[tokio::test]
async fn a_proxy_on_the_same_machine_does_not_open_the_origin_lock() {
    let app = app_behind_an_edge(Some("edge-secret"), None);
    let local = std::net::SocketAddr::from(([127, 0, 0, 1], 40000));
    for (forwarded, secret, expected) in [
        (None, None, StatusCode::OK),
        (Some("203.0.113.9"), None, StatusCode::FORBIDDEN),
        (Some("127.0.0.1"), None, StatusCode::FORBIDDEN),
        (Some("203.0.113.9"), Some("edge-secret"), StatusCode::OK),
    ] {
        let mut req = Request::builder()
            .uri("/openapi.json")
            .extension(axum::extract::ConnectInfo(local));
        if let Some(chain) = forwarded {
            req = req.header("x-forwarded-for", chain);
        }
        if let Some(secret) = secret {
            req = req.header(blok_server::operator::ORIGIN_HEADER, secret);
        }
        let res = app.clone().oneshot(req.body(Body::empty()).unwrap()).await;
        assert_eq!(res.unwrap().status(), expected, "{forwarded:?} {secret:?}");
    }
}
