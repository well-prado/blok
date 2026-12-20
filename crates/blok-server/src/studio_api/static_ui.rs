//! Safe static asset server for `apps/studio/dist` mounted under `/__blok`.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;

use crate::studio_api::StudioState;

pub fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok", get(serve_index))
        .route("/__blok/", get(serve_index))
        .route("/__blok/assets/*path", get(serve_asset))
}

/// Serves static assets and SPA `index.html` fallback from a project's `public/` directory.
/// Never shadows API/system prefixes (`/api`, `/__blok`, `/mcp`, `/metrics`, `/openapi.json`, `/health`).
/// Only a browser navigation (GET/HEAD accepting `text/html`) gets `index.html`: an API call to
/// a route no workflow serves gets a JSON 404, so a client never parses the page as data.
///
/// A page app (`pages`, its Inertia setup) has no `index.html` fallback: its pages are workflow routes, and the
/// `index.html` its Vite build leaves in `public/` is the client's dev entry, not a page. A path
/// with a hidden segment (`.blok-ssr-url`, `.vite/`) is never served, but `.well-known/`.
pub(crate) async fn serve_public_spa(
    dir: PathBuf,
    pages: Option<Arc<blok_http::Inertia>>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let raw_path = uri.path();
    if is_non_spa_prefix(raw_path) || (method != Method::GET && method != Method::HEAD) {
        return not_found(&method, raw_path);
    }
    let trimmed = raw_path.trim_start_matches('/');
    let mut safe_rel = PathBuf::new();
    if !trimmed.is_empty() {
        let Some(rel) = sanitize_rel_path(trimmed) else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        if is_hidden(&rel) {
            return not_found(&method, raw_path);
        }
        if let Some(resolved) = resolve_contained_file(dir.clone(), rel.clone()).await {
            return serve_file(&resolved).await;
        }
        safe_rel = rel;
    }
    if !accepts_html(&headers) {
        return not_found(&method, raw_path);
    }
    if let Some(setup) = pages {
        return missing_page(&setup, &method, &headers, &uri).await;
    }
    match nearest_index(dir, safe_rel).await {
        Some(index) => serve_file(&index).await,
        None => not_found(&method, raw_path),
    }
}

/// The `index.html` of the deepest directory on the path that has one, so several SPAs can share
/// `public/` (`/god-mode/settings` gets `public/god-mode/index.html`, anything else the root's).
async fn nearest_index(dir: PathBuf, rel: PathBuf) -> Option<PathBuf> {
    // Deepest first, the path itself included: `/god-mode` is the admin app's own root.
    for candidate in rel.ancestors().map(|a| a.join("index.html")) {
        if let Some(found) = resolve_contained_file(dir.clone(), candidate).await {
            return Some(found);
        }
    }
    None
}

/// A segment that starts with `.` (a build's own files), except `.well-known`.
fn is_hidden(rel: &Path) -> bool {
    rel.components().any(|c| {
        let seg = c.as_os_str().to_string_lossy();
        seg.starts_with('.') && seg != ".well-known"
    })
}

/// A browser's visit to a page app path no route serves: the app's error page with 404, else
/// plain HTML.
async fn missing_page(
    setup: &blok_http::Inertia,
    method: &Method,
    headers: &HeaderMap,
    uri: &Uri,
) -> Response {
    let request = blok_http::HttpRequest {
        method: method.as_str().to_owned(),
        headers: headers
            .iter()
            .filter_map(|(name, value)| {
                let value = value.to_str().ok()?.to_owned();
                Some((
                    name.as_str().to_owned(),
                    blok_http::HeaderValue::Single(value),
                ))
            })
            .collect(),
        ..blok_http::HttpRequest::default()
    };
    let url = uri.path_and_query().map_or("/", |p| p.as_str());
    let log = blok_engine::NoopLogger;
    match blok_http::inertia::not_found(setup, &request, url, &log).await {
        Some(ans) => into_response(ans),
        None => not_found_html(),
    }
}

fn into_response(ans: blok_http::HttpAnswer) -> Response {
    let status = StatusCode::from_u16(ans.status).unwrap_or(StatusCode::NOT_FOUND);
    let mut out = HeaderMap::new();
    for (name, value) in ans.headers {
        if let (Ok(name), Ok(value)) = (
            header::HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(&value),
        ) {
            out.append(name, value);
        }
    }
    match ans.raw_body {
        Some(raw) => (status, out, raw).into_response(),
        None => (status, out, axum::Json(ans.body)).into_response(),
    }
}

/// A browser's visit to a page app path no route serves, when the app has no error page.
fn not_found_html() -> Response {
    let html = "<!DOCTYPE html>\n<html lang=\"en\">\n<head><meta charset=\"utf-8\" /><title>404</title></head>\n<body><h1>404</h1><p>This page does not exist.</p></body>\n</html>\n";
    (
        StatusCode::NOT_FOUND,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        )],
        html,
    )
        .into_response()
}

fn accepts_html(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("text/html"))
}

fn not_found(method: &Method, path: &str) -> Response {
    let body = serde_json::json!({
        "error": "not_found",
        "message": format!("No route for {method} {path}."),
    });
    (StatusCode::NOT_FOUND, axum::Json(body)).into_response()
}

fn is_non_spa_prefix(path: &str) -> bool {
    path == "/api"
        || path.starts_with("/api/")
        || path == "/__blok"
        || path.starts_with("/__blok/")
        || path == "/mcp"
        || path.starts_with("/mcp/")
        || path == "/metrics"
        || path == "/openapi.json"
        || path == "/health"
}

async fn resolve_contained_file(root: PathBuf, rel: PathBuf) -> Option<PathBuf> {
    let full = root.join(rel);
    tokio::task::spawn_blocking(move || {
        let root_canon = std::fs::canonicalize(&root).ok()?;
        let full_canon = std::fs::canonicalize(&full).ok()?;
        (full_canon.starts_with(&root_canon) && full_canon.is_file()).then_some(full_canon)
    })
    .await
    .ok()
    .flatten()
}

async fn serve_index(State(state): State<StudioState>) -> Response {
    if let Some(dir) = &state.studio_dist_dir {
        let index = dir.join("index.html");
        if index.is_file() {
            return serve_file(&index).await;
        }
    }
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        )],
        "<!doctype html><html><body><h1>Blok 3 Studio API</h1><p>Build <code>apps/studio</code> and pass <code>--studio-dir apps/studio/dist</code> to serve the Studio SPA.</p></body></html>",
    )
        .into_response()
}

async fn serve_asset(
    State(state): State<StudioState>,
    AxumPath(rel_path): AxumPath<String>,
) -> Response {
    let Some(dir) = &state.studio_dist_dir else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(safe_rel) = sanitize_rel_path(&rel_path) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let assets_root = dir.join("assets");
    match resolve_contained_file(assets_root, safe_rel).await {
        Some(path) => serve_file(&path).await,
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn sanitize_rel_path(raw: &str) -> Option<PathBuf> {
    let mut clean = PathBuf::new();
    for comp in Path::new(raw).components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(clean)
}

async fn serve_file(path: &Path) -> Response {
    let owned = path.to_path_buf();
    let Ok(Ok(bytes)) = tokio::task::spawn_blocking(move || std::fs::read(owned)).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mime = mime_for_path(path);
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, HeaderValue::from_static(mime))],
        bytes,
    )
        .into_response()
}

fn mime_for_path(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        _ => "application/octet-stream",
    }
}
