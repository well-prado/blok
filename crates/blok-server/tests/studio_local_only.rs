//! `blokctl dev` has no sign-in on `/__blok`, so another site's page must not reach it (BLOK-432):
//! neither by sending requests to localhost nor through a name of its own that resolves to it.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use blok_engine::{EngineBuilder, RunJournal, StudioMetadataStore, TraceStore};
use blok_server::local_only::AllowedHosts;
use blok_server::{BlokServerBuilder, ServerConfig};
use blok_store_memory::MemoryStore;
use tower::ServiceExt;

fn app(allowed: &str) -> Router {
    let store = Arc::new(MemoryStore::new());
    let (engine, shapes) = EngineBuilder::new().build().unwrap();
    BlokServerBuilder::new(Arc::new(engine), vec![], shapes)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>)
        .metadata_store(store as Arc<dyn StudioMetadataStore>)
        .config(ServerConfig {
            enforce_runtime_readiness: false,
            dev_allowed_hosts: AllowedHosts::parse(allowed),
            ..ServerConfig::default()
        })
        .build()
        .unwrap()
        .into_router()
}

async fn status(app: &Router, method: &str, path: &str, headers: &[(&str, &str)]) -> StatusCode {
    let mut req = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let body = if method == "GET" { "" } else { r#"{"a":1}"# };
    let req = req.header("content-type", "application/json");
    let res = app.clone().oneshot(req.body(Body::from(body)).unwrap());
    res.await.unwrap().status()
}

const RUNS: &str = "/__blok/api/runs";
const WRITE: &str = "/__blok/api/metadata/prefs/theme";

#[tokio::test]
async fn a_name_that_is_not_this_machines_is_refused() {
    let app = app("");
    for host in [
        "evil.example",
        "evil.example:3000",
        "localhost.evil.example",
        "127.0.0.1.evil.example",
    ] {
        // Rebound, the page's own Origin equals the Host.
        let origin = format!("http://{host}");
        for headers in [
            vec![("host", host)],
            vec![("host", host), ("origin", &origin)],
        ] {
            assert_eq!(
                status(&app, "GET", RUNS, &headers).await,
                StatusCode::FORBIDDEN,
                "{host}"
            );
        }
    }
    let ours = [
        "localhost:3000",
        "LOCALHOST",
        "shop.localhost:3000",
        "127.0.0.1:3000",
        "[::1]:3000",
        "192.168.0.7:3000",
    ];
    for host in ours {
        assert_eq!(
            status(&app, "GET", RUNS, &[("host", host)]).await,
            StatusCode::OK,
            "{host}"
        );
    }
}

#[tokio::test]
async fn another_sites_page_neither_writes_nor_reads() {
    let app = app("");
    let from = |origin| [("host", "localhost:3000"), ("origin", origin)];
    for origin in [
        "https://evil.example",
        "null",
        "http://localhost.evil.example",
        "http://192.168.0.9:3000",
    ] {
        for (method, path) in [
            ("PUT", WRITE),
            ("GET", RUNS),
            ("GET", "/__blok/realtime/ws"),
        ] {
            let got = status(&app, method, path, &from(origin)).await;
            assert_eq!(got, StatusCode::FORBIDDEN, "{method} {path} from {origin}");
        }
    }
    let hidden = [("host", "localhost:3000"), ("sec-fetch-site", "cross-site")];
    assert_eq!(
        status(&app, "PUT", WRITE, &hidden).await,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn studio_tools_and_links_keep_working() {
    let app = app("");
    for headers in [
        vec![],
        vec![("host", "localhost:3000")],
        vec![
            ("host", "localhost:3000"),
            ("origin", "http://localhost:3000"),
        ],
        // Studio's own dev server, on another port.
        vec![
            ("host", "localhost:3000"),
            ("origin", "http://127.0.0.1:5555"),
        ],
        vec![
            ("host", "192.168.0.7:3000"),
            ("origin", "http://192.168.0.7:3000"),
        ],
    ] {
        assert!(
            status(&app, "PUT", WRITE, &headers).await.is_success(),
            "{headers:?}"
        );
    }
    let link = [("host", "localhost:3000"), ("sec-fetch-site", "cross-site")];
    assert_eq!(status(&app, "GET", RUNS, &link).await, StatusCode::OK);
}

#[tokio::test]
async fn a_name_the_developer_allows_and_the_apps_own_routes_pass() {
    let tunnel = [
        ("host", "shop.tunnel.example"),
        ("origin", "https://shop.tunnel.example"),
    ];
    assert_eq!(
        status(&app("Shop.tunnel.example, other"), "GET", RUNS, &tunnel).await,
        StatusCode::OK
    );
    assert_eq!(
        status(&app(""), "GET", "/health", &tunnel).await,
        StatusCode::OK
    );
}

/// Pausing a workflow, or clearing what others read, asks for more than these routes do (BLOK-690).
#[tokio::test]
async fn what_blok_keeps_is_not_reached_as_metadata() {
    let app = app("");
    let host = [("host", "localhost:3000")];
    for namespace in [
        "blok.pauses",
        "blok.cron",
        "studio-read-notices",
        "studio-drafts",
        "run-deletions",
    ] {
        let list = format!("/__blok/api/metadata/{namespace}");
        let one = format!("{list}/any");
        for (method, path) in [
            ("GET", &list),
            ("GET", &one),
            ("PUT", &one),
            ("DELETE", &one),
        ] {
            let got = status(&app, method, path, &host).await;
            assert_eq!(got, StatusCode::FORBIDDEN, "{method} {path}");
        }
    }
    assert_eq!(status(&app, "PUT", WRITE, &host).await, StatusCode::OK);
}
