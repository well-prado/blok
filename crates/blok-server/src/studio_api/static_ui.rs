//! Safe static asset server for `apps/studio/dist` mounted under `/__blok`.

use std::path::{Component, Path, PathBuf};

use axum::Router;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;

use crate::studio_api::StudioState;

pub fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok", get(serve_index))
        .route("/__blok/", get(serve_index))
        .route("/__blok/assets/*path", get(serve_asset))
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
    let full = assets_root.join(safe_rel);
    let resolved = tokio::task::spawn_blocking(move || {
        let root_canon = std::fs::canonicalize(&assets_root).ok()?;
        let full_canon = std::fs::canonicalize(&full).ok()?;
        if !full_canon.starts_with(&root_canon) || !full_canon.is_file() {
            return None;
        }
        Some(full_canon)
    })
    .await
    .ok()
    .flatten();
    match resolved {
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
