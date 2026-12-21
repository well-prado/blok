//! Studio's dashboards (CLOUD-12): `dashboards/<name>.json` served read-only at
//! `/__blok/api/dashboards`, behind Studio's auth like every other Studio route.
#![allow(clippy::unwrap_used)]

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use blok_domain::Principal;
use blok_engine::EngineBuilder;
use blok_http::{Authenticator, HttpRequest};
use blok_server::{BlokServerBuilder, ServerConfig};
use serde_json::{Value, json};
use tower::ServiceExt;

/// Knows no token: every Studio request is unauthenticated.
struct NoTokens;

#[async_trait]
impl Authenticator for NoTokens {
    async fn authenticate(&self, _req: &HttpRequest) -> Option<Principal> {
        None
    }
}

fn dashboards_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "blok-dashboards-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let overview = json!({ "title": "BLOK overview", "panels": [
        { "id": 1, "title": "Runs", "type": "stat", "grid": { "x": 0, "y": 0, "w": 4, "h": 4 } }
    ] });
    std::fs::write(dir.join("blok-overview.json"), overview.to_string()).unwrap();
    std::fs::write(dir.join("broken.json"), "{ not json").unwrap();
    std::fs::write(dir.join("notes.txt"), "not a dashboard").unwrap();
    dir
}

fn app(dir: Option<PathBuf>, require_auth: bool) -> Router {
    let (engine, shapes) = EngineBuilder::new().build().unwrap();
    let mut builder =
        BlokServerBuilder::new(Arc::new(engine), vec![], shapes).config(ServerConfig {
            studio_require_auth: require_auth,
            enforce_runtime_readiness: false,
            ..ServerConfig::default()
        });
    if let Some(dir) = dir {
        builder = builder.dashboards_dir(dir);
    }
    if require_auth {
        builder = builder.authenticator(Arc::new(NoTokens));
    }
    builder.build().unwrap().into_router()
}

async fn get(app: &Router, uri: &str) -> (StatusCode, Value) {
    let res = app
        .clone()
        .oneshot(Request::get(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn lists_and_serves_the_apps_dashboards() {
    let dir = dashboards_dir();
    let app = app(Some(dir.clone()), false);
    let (status, list) = get(&app, "/__blok/api/dashboards").await;
    assert_eq!(status, StatusCode::OK);
    let items = list["dashboards"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{list}");
    assert_eq!(items[0]["name"], "blok-overview");
    assert_eq!(items[0]["title"], "BLOK overview");
    assert_eq!(items[0]["panels"], 1);
    assert_eq!(items[0]["file"], "dashboards/blok-overview.json");
    assert_eq!(items[1]["name"], "broken");
    assert!(items[1]["error"].is_string());

    let (status, one) = get(&app, "/__blok/api/dashboards/blok-overview").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(one["panels"][0]["type"], "stat");
    let (status, _) = get(&app, "/__blok/api/dashboards/blok-overview.json").await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = get(&app, "/__blok/api/dashboards/broken").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["error"], "invalid_dashboard");
    let (status, _) = get(&app, "/__blok/api/dashboards/missing").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = get(&app, "/__blok/api/dashboards/..%2Fsecret").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn without_a_folder_there_are_no_dashboards_and_auth_still_applies() {
    let (status, list) = get(&app(None, false), "/__blok/api/dashboards").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list, json!({ "dashboards": [] }));
    let (status, _) = get(&app(None, false), "/__blok/api/dashboards/x").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = get(&app(Some(dashboards_dir()), true), "/__blok/api/dashboards").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
