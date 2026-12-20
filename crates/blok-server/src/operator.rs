//! Production guard for the operator endpoints (`/metrics`, `/openapi.json`) and the default
//! security headers of every response.
//!
//! Under `blokctl serve` those endpoints describe the whole app (every route, every counter), which
//! is a map for an attacker: they answer only a token with the scope `blok:studio`, or, for
//! `/metrics`, the bearer `BLOK_METRICS_TOKEN` a scraper holds.
//!
//! Behind an edge (Cloudflare), `BLOK_ORIGIN_SECRET` makes the app answer only requests that carry
//! the edge's secret header, so nobody reaches it around the edge's WAF.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderName, HeaderValue as AxumHeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use blok_http::{Authenticator, HeaderValue, HttpRequest};
use serde_json::json;
use subtle::ConstantTimeEq;

use crate::studio_api::STUDIO_SCOPE;

/// A secret that never shows in `Debug` output (the server config is logged).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_empty() {
            "Secret(<empty>)"
        } else {
            "Secret(<redacted>)"
        })
    }
}

/// Who may read an operator endpoint.
#[derive(Clone)]
pub struct OperatorGuard {
    pub authenticator: Option<Arc<dyn Authenticator>>,
    /// Also accepted as `Authorization: Bearer <token>` (for a Prometheus scraper).
    pub scrape_token: Option<Secret>,
}

impl std::fmt::Debug for OperatorGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OperatorGuard")
            .field("has_authenticator", &self.authenticator.is_some())
            .field("scrape_token", &self.scrape_token)
            .finish()
    }
}

/// Middleware: the request passes with the scrape token or a `blok:studio` token, else 401/403.
pub async fn require_operator(
    State(guard): State<Arc<OperatorGuard>>,
    req: Request,
    next: Next,
) -> Response {
    let bearer = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim);
    if let (Some(token), Some(Secret(expected))) = (bearer, guard.scrape_token.as_ref())
        && !expected.is_empty()
        && bool::from(token.as_bytes().ct_eq(expected.as_bytes()))
    {
        return next.run(req).await;
    }
    let principal = match &guard.authenticator {
        Some(auth) => auth.authenticate(&as_http_request(&req)).await,
        None => None,
    };
    match principal {
        Some(p) if p.has_all_scopes(&[STUDIO_SCOPE.to_owned()]) => next.run(req).await,
        Some(_) => refuse(StatusCode::FORBIDDEN, "forbidden"),
        None => refuse(StatusCode::UNAUTHORIZED, "unauthenticated"),
    }
}

fn as_http_request(req: &Request) -> HttpRequest {
    let mut headers = BTreeMap::new();
    for (name, val) in req.headers() {
        if let Ok(s) = val.to_str() {
            headers.insert(
                name.as_str().to_ascii_lowercase(),
                HeaderValue::Single(s.to_owned()),
            );
        }
    }
    HttpRequest {
        method: req.method().as_str().to_owned(),
        headers,
        ..HttpRequest::default()
    }
}

fn refuse(status: StatusCode, error: &str) -> Response {
    (
        status,
        axum::Json(json!({
            "error": error,
            "message": format!("This endpoint needs a token with the scope \"{STUDIO_SCOPE}\"."),
        })),
    )
        .into_response()
}

/// The header the edge adds to every request it forwards (a Cloudflare Transform Rule).
pub const ORIGIN_HEADER: &str = "x-blok-origin";

/// Middleware (`BLOK_ORIGIN_SECRET`): a request passes only with the edge's secret header, from
/// the same machine, or to `/health`, `/ready` and `/metrics` (probes and the in-network scraper,
/// which `/metrics` guards itself). The header is removed before the app sees it, so no workflow
/// can read or log it. Anything else gets 403.
pub async fn require_origin(
    State(secret): State<Arc<Secret>>,
    mut req: Request,
    next: Next,
) -> Response {
    let carried = req.headers_mut().remove(ORIGIN_HEADER).is_some_and(|v| {
        !secret.0.is_empty() && bool::from(v.as_bytes().ct_eq(secret.0.as_bytes()))
    });
    if carried || origin_exempt(req.uri().path()) || from_loopback(&req) {
        return next.run(req).await;
    }
    (
        StatusCode::FORBIDDEN,
        axum::Json(json!({
            "error": "forbidden_origin",
            "message": "This app answers only through its edge.",
        })),
    )
        .into_response()
}

fn origin_exempt(path: &str) -> bool {
    matches!(path, "/health" | "/ready" | "/metrics")
}

fn from_loopback(req: &Request) -> bool {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|ConnectInfo(addr)| addr.ip().is_loopback())
}

/// The headers every production response carries unless the route set its own.
const SECURITY_HEADERS: [(&str, &str); 4] = [
    ("x-content-type-options", "nosniff"),
    ("x-frame-options", "SAMEORIGIN"),
    ("referrer-policy", "strict-origin-when-cross-origin"),
    (
        "strict-transport-security",
        "max-age=31536000; includeSubDomains",
    ),
];

/// Middleware: adds [`SECURITY_HEADERS`] that the response does not already have.
pub async fn security_headers(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    let headers = res.headers_mut();
    for (name, value) in SECURITY_HEADERS {
        let name = HeaderName::from_static(name);
        if !headers.contains_key(&name) {
            headers.insert(name, AxumHeaderValue::from_static(value));
        }
    }
    res
}

#[cfg(test)]
mod tests {
    use super::Secret;

    #[test]
    fn a_secret_never_prints() {
        assert_eq!(
            format!("{:?}", Secret("hunter2".to_owned())),
            "Secret(<redacted>)"
        );
    }
}
