//! gzip and brotli by `Accept-Encoding` (P1-5), for files and upstream responses alike.
//!
//! Only text-like types are compressed: images, video, fonts already packed and archives gain
//! nothing. Left alone too: a body its upstream encoded, one under [`MIN_SIZE`], a part of a file
//! (`206`), Server-Sent Events, `Cache-Control: no-transform` and answers with no body. A
//! streamed body stays streamed: the encoder flushes whenever the upstream pauses.

use std::convert::Infallible;
use std::future::{Ready, ready};
use std::task::{Context, Poll};

use http::header::{ACCEPT_ENCODING, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_TYPE, ETAG};
use http::{Extensions, HeaderMap, HeaderValue, Method, Request, Response, StatusCode, Version};
use http_body_util::BodyExt;
use tower::{Service, ServiceExt};
use tower_http::compression::Compression;
use tower_http::compression::predicate::{Predicate, SizeAbove};

use crate::proxy::{BoxError, ProxyBody};

/// Bodies known to be smaller are sent as they are (Caddy's `minimum_length`).
const MIN_SIZE: u16 = 512;

/// What a request says about encodings, kept while the request itself goes upstream.
pub(crate) struct Accepts {
    encodings: Vec<HeaderValue>,
    head: bool,
}

impl Accepts {
    pub(crate) fn of<B>(req: &Request<B>) -> Self {
        Self {
            encodings: req
                .headers()
                .get_all(ACCEPT_ENCODING)
                .iter()
                .cloned()
                .collect(),
            head: req.method() == Method::HEAD,
        }
    }
}

/// `response` in the best encoding the client accepts, or as it is. One that could have been
/// encoded says `Vary: Accept-Encoding` either way, so a cache keeps the variants apart.
pub(crate) async fn compress(
    response: Response<ProxyBody>,
    accepts: Accepts,
) -> Response<ProxyBody> {
    if accepts.head {
        return response;
    }
    let encoded_before = response.headers().contains_key(CONTENT_ENCODING);
    // The layer reads the request's `Accept-Encoding`; the answer it wraps is the request's body.
    let mut request = Request::new(response);
    for value in accepts.encodings {
        request.headers_mut().append(ACCEPT_ENCODING, value);
    }
    let layer = Compression::new(Unwrap).compress_when(SizeAbove::new(MIN_SIZE).and(worth_it));
    let Ok(mut response) = layer.oneshot(request).await;
    if !encoded_before && response.headers().contains_key(CONTENT_ENCODING) {
        weaken_etag(response.headers_mut());
    }
    response.map(|body| body.map_err(BoxError::from).boxed())
}

/// The service under the layer: answers with the response its request carries.
struct Unwrap;

impl<B> Service<Request<Response<B>>> for Unwrap {
    type Response = Response<B>;
    type Error = Infallible;
    type Future = Ready<Result<Response<B>, Infallible>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: Request<Response<B>>) -> Self::Future {
        ready(Ok(request.into_body()))
    }
}

fn worth_it(status: StatusCode, _: Version, headers: &HeaderMap, _: &Extensions) -> bool {
    let no_transform = headers
        .get_all(CACHE_CONTROL)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|v| v.to_ascii_lowercase().contains("no-transform"));
    let no_body = matches!(
        status,
        StatusCode::SWITCHING_PROTOCOLS
            | StatusCode::NO_CONTENT
            | StatusCode::NOT_MODIFIED
            | StatusCode::PARTIAL_CONTENT
    );
    !no_transform && !no_body && is_compressible(headers)
}

/// Whether the `Content-Type` is one that shrinks: text, or a format written as text.
pub(crate) fn is_compressible(headers: &HeaderMap) -> bool {
    let Some(value) = headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let mime = value.split(';').next().unwrap_or_default();
    let mime = mime.trim().to_ascii_lowercase();
    match mime.as_str() {
        "text/event-stream" => false,
        "application/json"
        | "application/javascript"
        | "application/x-javascript"
        | "application/xml"
        | "application/x-ndjson"
        | "application/wasm"
        | "application/vnd.ms-fontobject"
        | "font/ttf"
        | "font/otf"
        | "image/svg+xml"
        | "image/x-icon"
        | "image/vnd.microsoft.icon"
        | "image/bmp" => true,
        other => other.starts_with("text/") || other.ends_with("+json") || other.ends_with("+xml"),
    }
}

/// A strong `ETag` names exact bytes, which the encoded body no longer has (RFC 9110 §8.8.1).
/// `If-None-Match` compares weakly, so the client still gets its `304`.
fn weaken_etag(headers: &mut HeaderMap) {
    let weak = headers
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .filter(|v| v.starts_with('"'))
        .and_then(|v| HeaderValue::from_str(&format!("W/{v}")).ok());
    if let Some(weak) = weak {
        headers.insert(ETAG, weak);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(mime: &'static str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static(mime));
        headers
    }

    #[test]
    fn only_text_like_types_are_compressed() {
        for mime in [
            "text/html; charset=utf-8",
            "Application/JSON",
            "application/problem+json",
            "image/svg+xml",
            "application/wasm",
        ] {
            assert!(is_compressible(&typed(mime)), "{mime}");
        }
        for mime in [
            "text/event-stream",
            "image/png",
            "font/woff2",
            "application/zip",
            "application/grpc",
            "application/octet-stream",
        ] {
            assert!(!is_compressible(&typed(mime)), "{mime}");
        }
        assert!(!is_compressible(&HeaderMap::new()));
    }

    #[test]
    fn a_strong_etag_turns_weak_once() {
        let mut headers = HeaderMap::new();
        headers.insert(ETAG, HeaderValue::from_static("\"a\""));
        weaken_etag(&mut headers);
        assert_eq!(headers[ETAG], "W/\"a\"");
        weaken_etag(&mut headers);
        assert_eq!(headers[ETAG], "W/\"a\"");
    }
}
