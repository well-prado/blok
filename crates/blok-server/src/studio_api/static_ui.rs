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
/// a route no workflow serves gets a JSON 404, so a client never parses the page as data. The site's
/// own address, `/`, is also the page for a client that takes anything (CLOUD-293): link previews
/// and crawlers send `*/*`, or no `Accept`.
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
            return serve_file_for(&resolved, &headers).await;
        }
        safe_rel = rel;
    }
    let front_door = trimmed.is_empty() && pages.is_none() && accepts_anything(&headers);
    if !accepts_html(&headers) && !front_door {
        return not_found(&method, raw_path);
    }
    if let Some(setup) = pages {
        return missing_page(&setup, &method, &headers, &uri).await;
    }
    match nearest_index(dir, safe_rel).await {
        Some(index) => serve_file_for(&index, &headers).await,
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
    let html = blok_http::inertia::plain_page(404, "This page does not exist.", None);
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

/// The script a page app's pages load for the errors no page of theirs can show. Its address
/// changes with its content, so a browser may keep it.
pub(crate) async fn page_errors() -> Response {
    let headers = [
        (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
        (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
    ];
    (headers, blok_http::inertia::PAGE_ERRORS_JS).into_response()
}

fn accepts_html(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("text/html"))
}

/// No `Accept`, or one with `*/*`: the client did not ask for data, nor for a page.
fn accepts_anything(headers: &HeaderMap) -> bool {
    let mut asked = headers.get_all(header::ACCEPT).iter().peekable();
    asked.peek().is_none()
        || asked
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .any(|range| range.split(';').next().is_some_and(|r| r.trim() == "*/*"))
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
    serve_file_for(path, &HeaderMap::new()).await
}

/// A file with its `ETag` (CLOUD-45): `If-None-Match` that names it gets `304`, and a single
/// `Range: bytes=..` gets `206` with that part (`416` when it lies past the end; ignored when an
/// `If-Range` names another version or several ranges are asked). Every answer says
/// `Accept-Ranges: bytes`.
async fn serve_file_for(path: &Path, headers: &HeaderMap) -> Response {
    let owned = path.to_path_buf();
    let Ok(Ok(bytes)) = tokio::task::spawn_blocking(move || std::fs::read(owned)).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let etag = etag_of(&bytes);
    let mut base = HeaderMap::new();
    base.insert(header::CACHE_CONTROL, cache_control_for(path));
    base.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Ok(value) = HeaderValue::from_str(&etag) {
        base.insert(header::ETAG, value);
    }
    if if_none_match(headers, &etag) {
        return (StatusCode::NOT_MODIFIED, base).into_response();
    }
    base.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(mime_for_path(path)),
    );
    let len = bytes.len();
    match asked_range(headers, &etag, len) {
        Asked::Whole => (StatusCode::OK, base, bytes).into_response(),
        Asked::Part(start, end) => {
            if let Ok(value) = HeaderValue::from_str(&format!("bytes {start}-{end}/{len}")) {
                base.insert(header::CONTENT_RANGE, value);
            }
            let part = bytes
                .get(start..=end)
                .map(<[u8]>::to_vec)
                .unwrap_or_default();
            (StatusCode::PARTIAL_CONTENT, base, part).into_response()
        }
        Asked::Unsatisfiable => {
            if let Ok(value) = HeaderValue::from_str(&format!("bytes */{len}")) {
                base.insert(header::CONTENT_RANGE, value);
            }
            (StatusCode::RANGE_NOT_SATISFIABLE, base).into_response()
        }
    }
}

/// A strong validator from the content: the first 16 hex digits of its SHA-256, quoted.
fn etag_of(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let hex = digest.iter().take(8).fold(String::new(), |mut out, b| {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
        out
    });
    format!("\"{hex}\"")
}

/// `If-None-Match` names this version (`*`, or the tag, weak or strong: a weak comparison).
fn if_none_match(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|tag| tag.trim().trim_start_matches("W/"))
        .any(|tag| tag == "*" || tag == etag)
}

#[derive(Debug, PartialEq, Eq)]
enum Asked {
    Whole,
    /// First and last byte, both included.
    Part(usize, usize),
    Unsatisfiable,
}

/// What a `Range` header asks of a file of `len` bytes. Only one `bytes` range is served;
/// anything else (several ranges, another unit, an `If-Range` that is not this version) gets the
/// whole file, as RFC 9110 allows.
fn asked_range(headers: &HeaderMap, etag: &str, len: usize) -> Asked {
    let Some(range) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) else {
        return Asked::Whole;
    };
    let other_version = headers
        .get(header::IF_RANGE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim() != etag);
    let Some(spec) = range.trim().strip_prefix("bytes=") else {
        return Asked::Whole;
    };
    if other_version || spec.contains(',') {
        return Asked::Whole;
    }
    let Some((first, last)) = spec.trim().split_once('-') else {
        return Asked::Whole;
    };
    let (first, last) = (first.trim(), last.trim());
    let parsed = if first.is_empty() {
        // The last `last` bytes.
        last.parse::<usize>()
            .ok()
            .filter(|n| *n > 0)
            .map(|n| (len.saturating_sub(n), len.saturating_sub(1)))
    } else {
        first.parse::<usize>().ok().map(|start| {
            let end = last
                .parse::<usize>()
                .map_or(len.saturating_sub(1), |e| e.min(len.saturating_sub(1)));
            (start, end)
        })
    };
    match parsed {
        None => Asked::Whole,
        Some((start, end)) if len == 0 || start >= len || start > end => Asked::Unsatisfiable,
        Some((start, end)) => Asked::Part(start, end),
    }
}

/// A file whose name carries its content hash (`index-B_4Xvezc.js`, as Vite writes it under
/// `assets/`) never changes: a CDN and the browser keep it a year, so an app that sleeps
/// (scale to zero) is not woken for it. Anything else is checked again on every use.
fn cache_control_for(path: &Path) -> HeaderValue {
    if is_hashed_asset(path) {
        HeaderValue::from_static("public, max-age=31536000, immutable")
    } else {
        HeaderValue::from_static("no-cache")
    }
}

/// A file directly under an `assets` folder named `<stem>-<hash>.<ext>`, the hash being the 8
/// URL-safe base64 characters Vite writes (with at least one digit or uppercase letter).
fn is_hashed_asset(path: &Path) -> bool {
    let in_assets = path
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|d| d == "assets");
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let Some((name, hash)) = stem
        .len()
        .checked_sub(8)
        .and_then(|at| stem.split_at_checked(at))
    else {
        return false;
    };
    in_assets
        && name.len() > 1
        && name.ends_with('-')
        && hash
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && hash
            .chars()
            .any(|c| c.is_ascii_digit() || c.is_ascii_uppercase())
}

fn mime_for_path(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "webp" => "image/webp",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "txt" => "text/plain; charset=utf-8",
        "wasm" => "application/wasm",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vite_hashed_asset_is_cached_for_a_year() {
        for hashed in [
            "public/assets/index-B_4Xvezc.js",
            "public/assets/Home-Bp90A-aQ.js",
            "public/assets/app-3f9a1c22.css",
        ] {
            let value = cache_control_for(Path::new(hashed));
            assert_eq!(value, "public, max-age=31536000, immutable", "{hashed}");
        }
    }

    #[test]
    fn other_public_files_are_revalidated() {
        for plain in [
            "public/index.html",
            "public/assets/logo.svg",
            "public/assets/my-logo.png",
            "public/robots.txt",
            "public/img/hero-B_4Xvezc.png",
        ] {
            assert_eq!(cache_control_for(Path::new(plain)), "no-cache", "{plain}");
        }
    }
}
