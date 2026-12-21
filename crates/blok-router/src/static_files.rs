//! Files a route serves from a folder before its upstreams (P1-7 `static`): a `GET` or `HEAD`
//! whose path names a file inside the folder gets it; anything else goes upstream.

use std::path::{Path, PathBuf};

use bytes::Bytes;
use http::header::{CONTENT_LENGTH, CONTENT_TYPE, HeaderValue};
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Empty, Full};

use crate::proxy::{BoxError, ProxyBody};

/// The file under `root` that `req` names, if it is a `GET` or `HEAD` and the file exists.
pub(crate) async fn lookup<B>(root: &Path, req: &Request<B>) -> Option<PathBuf> {
    if req.method() != Method::GET && req.method() != Method::HEAD {
        return None;
    }
    let rel = safe_relative(req.uri().path())?;
    let root = tokio::fs::canonicalize(root).await.ok()?;
    let mut path = root.join(rel);
    if tokio::fs::metadata(&path).await.ok()?.is_dir() {
        path = path.join("index.html");
    }
    // A link that leads out of the folder is not served.
    let path = tokio::fs::canonicalize(&path).await.ok()?;
    let meta = tokio::fs::metadata(&path).await.ok()?;
    (path.starts_with(&root) && meta.is_file()).then_some(path)
}

/// The request path as a relative path: no `..`, no hidden segment but `.well-known`, nothing
/// percent-encoded that could hide either.
fn safe_relative(path: &str) -> Option<PathBuf> {
    let mut rel = PathBuf::new();
    for segment in path.split('/').filter(|s| !s.is_empty()) {
        let hidden = segment.starts_with('.') && segment != ".well-known";
        if hidden || segment.contains('\\') || segment.contains('%') {
            return None;
        }
        rel.push(segment);
    }
    Some(rel)
}

/// Answers with the file at `path` (no body for `HEAD`).
pub(crate) async fn respond(path: &Path, head: bool) -> Response<ProxyBody> {
    let Ok(bytes) = tokio::fs::read(path).await else {
        let mut response = Response::new(Empty::new().map_err(BoxError::from).boxed());
        *response.status_mut() = StatusCode::NOT_FOUND;
        return response;
    };
    let len = bytes.len();
    let body = if head {
        Empty::new().map_err(BoxError::from).boxed()
    } else {
        Full::new(Bytes::from(bytes))
            .map_err(BoxError::from)
            .boxed()
    };
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type(path)));
    headers.insert(CONTENT_LENGTH, HeaderValue::from(len));
    response
}

fn content_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("json" | "map") => "application/json",
        Some("txt") => "text/plain; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("wasm") => "application/wasm",
        Some("pdf") => "application/pdf",
        Some("xml") => "application/xml",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_inside_the_folder() {
        assert_eq!(safe_relative("/a/b.css"), Some(PathBuf::from("a/b.css")));
        assert_eq!(safe_relative("/"), Some(PathBuf::new()));
        assert_eq!(safe_relative("/../etc/passwd"), None);
        assert_eq!(safe_relative("/a/%2e%2e/x"), None);
        assert_eq!(safe_relative("/.env"), None);
        assert!(safe_relative("/.well-known/x").is_some());
    }
}
