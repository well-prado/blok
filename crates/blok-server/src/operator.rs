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

use axum::Router;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderName, HeaderValue as AxumHeaderValue, StatusCode, Uri, header};
use axum::middleware::{Next, from_fn_with_state};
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
    let http = as_http_request(&req);
    if blok_http::cross_site_cookie_write(&http) {
        let message = "A page on another site sent this request.";
        let body = json!({ "error": "cross_origin_request", "message": message });
        return (StatusCode::FORBIDDEN, axum::Json(body)).into_response();
    }
    let principal = match &guard.authenticator {
        Some(auth) => auth.authenticate(&http).await,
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

/// The caller's address as Cloudflare saw it, sent on every request it forwards.
pub const EDGE_CLIENT_HEADER: &str = "cf-connecting-ip";

/// The path as the caller wrote it, which the edge sends when it has an encoded slash (CLOUD-422):
/// a proxy between the edge and the app (Azure Container Apps' Envoy) turns `%2F` into `/`.
pub const PATH_HEADER: &str = "x-blok-path";

/// What [`require_origin`] works with: the secrets it takes and the log of whom it refused.
#[derive(Debug, Default)]
pub struct OriginLock {
    secrets: Vec<Secret>,
    refusals: crate::refusals::Refusals,
}

impl OriginLock {
    #[must_use]
    pub fn new(secrets: Vec<Secret>) -> Self {
        Self {
            secrets,
            refusals: crate::refusals::Refusals::default(),
        }
    }
}

/// Middleware (`BLOK_ORIGIN_SECRET`): a request passes only with the edge's secret header, sent by a
/// process of the same machine (not through a proxy on it, such as BLOK's own edge), or to `/health`, `/ready` and `/metrics` (probes and the in-network scraper,
/// which `/metrics` guards itself). The header is removed before the app sees it, so no workflow
/// can read or log it. Anything else gets 403 and a line in the log with who asked. While the secret is rotated the next one
/// (`BLOK_ORIGIN_SECRET_NEXT`) passes too.
///
/// A request that carried the secret came through the edge, so its `CF-Connecting-IP` is the
/// caller: it replaces `X-Forwarded-For`, whose last entry would otherwise be the edge's own
/// address, shared by every caller that edge serves (`rateLimit`, `${request.ip}`). Its
/// [`PATH_HEADER`] gives the path back its encoded slashes, before any route is chosen.
pub async fn require_origin(
    State(lock): State<Arc<OriginLock>>,
    mut req: Request,
    next: Next,
) -> Response {
    let carried = req.headers_mut().remove(ORIGIN_HEADER).is_some_and(|v| {
        lock.secrets
            .iter()
            .any(|secret| bool::from(v.as_bytes().ct_eq(secret.0.as_bytes())))
    });
    let written = req.headers_mut().remove(PATH_HEADER);
    if carried {
        trust_edge_client(req.headers_mut());
        if let Some(uri) = written.and_then(|path| with_written_path(req.uri(), &path)) {
            *req.uri_mut() = uri;
        }
    }
    if carried || origin_exempt(req.uri().path()) || from_loopback(&req) {
        return next.run(req).await;
    }
    lock.refusals.note(&req);
    (
        StatusCode::FORBIDDEN,
        axum::Json(json!({
            "error": "forbidden_origin",
            "message": "This app answers only through its edge.",
        })),
    )
        .into_response()
}

/// Puts the edge's `CF-Connecting-IP` in `X-Forwarded-For` as its only entry, when it is an
/// address; else leaves the headers as they came.
fn trust_edge_client(headers: &mut axum::http::HeaderMap) {
    let client = headers
        .get(EDGE_CLIENT_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<std::net::IpAddr>().ok());
    if let Some(ip) = client
        && let Ok(value) = axum::http::HeaderValue::from_str(&ip.to_string())
    {
        headers.insert("x-forwarded-for", value);
    }
}

/// `uri` with the path the caller wrote, when the two differ only in slashes that came encoded.
/// Any other path is not taken: what the proxy in between saw and checked is what runs.
fn with_written_path(uri: &Uri, written: &axum::http::HeaderValue) -> Option<Uri> {
    let written = written.to_str().ok()?;
    if written.replace("%2F", "/").replace("%2f", "/") != uri.path() {
        return None;
    }
    let target = match uri.query() {
        Some(query) => format!("{written}?{query}"),
        None => written.to_owned(),
    };
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(target.parse().ok()?);
    Uri::from_parts(parts).ok()
}

fn origin_exempt(path: &str) -> bool {
    matches!(path, "/health" | "/ready" | "/metrics")
}

/// A caller on this machine. A proxy on it is not one: it speaks for whoever called it, and says so
/// in `X-Forwarded-For`.
fn from_loopback(req: &Request) -> bool {
    if req.headers().contains_key("x-forwarded-for") {
        return false;
    }
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|ConnectInfo(addr)| addr.ip().is_loopback())
}

/// The headers every production response carries unless the route set its own. The transport one
/// speaks only for the app's own host: with `includeSubDomains`, an app on `example.com` would shut
/// every other site of that domain that still answers plain http.
const SECURITY_HEADERS: [(&str, &str); 4] = [
    ("x-content-type-options", "nosniff"),
    ("x-frame-options", "SAMEORIGIN"),
    ("referrer-policy", "strict-origin-when-cross-origin"),
    ("strict-transport-security", "max-age=31536000"),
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

/// `BLOK_DEPLOY_ID` as a header value: up to 64 letters, digits, `-` and `_`, else nothing.
fn deploy_header(id: &str) -> Option<AxumHeaderValue> {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
    if id.is_empty() || id.len() > 64 || !id.bytes().all(plain) {
        return None;
    }
    AxumHeaderValue::from_str(id).ok()
}

/// `x-blok-deploy` on every response of `router`, over whatever the app set, when `id` is a deploy's
/// (`BLOK_DEPLOY_ID`, see [`deploy_header`]). A process that puts routes of its own around the app
/// (`/ready`) names them by calling this last.
pub fn with_deploy_name(router: Router, id: Option<&str>) -> Router {
    match id.and_then(deploy_header) {
        Some(id) => crate::around(router, from_fn_with_state(id, name_deploy)),
        None => router,
    }
}

async fn name_deploy(State(id): State<AxumHeaderValue>, req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    res.headers_mut()
        .insert(HeaderName::from_static("x-blok-deploy"), id);
    res
}

/// Middleware for `blokctl dev`: drops `Secure` from every `Set-Cookie` (but a `SameSite=None`
/// one, which a browser refuses without it), so the session and flash cookies work on
/// `http://localhost` in every browser.
pub async fn plain_http_cookies(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    let lines: Vec<AxumHeaderValue> = res
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|line| match line.to_str() {
            Ok(text) => AxumHeaderValue::from_str(&without_secure(text)).unwrap_or(line.clone()),
            Err(_) => line.clone(),
        })
        .collect();
    let headers = res.headers_mut();
    headers.remove(header::SET_COOKIE);
    for line in lines {
        headers.append(header::SET_COOKIE, line);
    }
    res
}

/// A `Set-Cookie` line with no `Secure` attribute, unless it is `SameSite=None`.
fn without_secure(line: &str) -> String {
    let parts: Vec<&str> = line.split(';').collect();
    let same_site_none = parts
        .iter()
        .any(|p| p.trim().eq_ignore_ascii_case("samesite=none"));
    if same_site_none {
        return line.to_owned();
    }
    parts
        .into_iter()
        .filter(|p| !p.trim().eq_ignore_ascii_case("secure"))
        .collect::<Vec<_>>()
        .join(";")
}

#[cfg(test)]
mod tests {
    use super::{Secret, trust_edge_client, with_written_path};
    use axum::http::{HeaderMap, HeaderValue};

    #[test]
    fn a_written_path_is_taken_only_when_it_differs_in_encoded_slashes() {
        let taken = |uri: &str, written: &str| {
            with_written_path(
                &uri.parse().unwrap(),
                &HeaderValue::from_str(written).unwrap(),
            )
            .map(|u| u.to_string())
        };
        let back = |uri, written| taken(uri, written).unwrap();
        assert_eq!(
            back("/files/a/b%20c?x=%2F", "/files/a%2Fb%20c"),
            "/files/a%2Fb%20c?x=%2F"
        );
        assert_eq!(back("/a/b", "/a%2fb"), "/a%2fb");
        assert_eq!(back("http://app/a/b?q", "/a%2Fb"), "http://app/a%2Fb?q");
        for other in [
            "/files/b",
            "/files/a",
            "/files/a%252Fb",
            "/files/a%2Fb?admin=1",
            "files/a%2Fb",
            "",
        ] {
            assert_eq!(taken("/files/a/b", other), None, "{other}");
        }
    }

    #[test]
    fn the_edges_client_address_replaces_the_forwarded_chain() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("203.0.113.9, 172.70.1.1"),
        );
        headers.insert(
            "cf-connecting-ip",
            HeaderValue::from_static(" 198.51.100.7 "),
        );
        trust_edge_client(&mut headers);
        assert_eq!(headers["x-forwarded-for"], "198.51.100.7");

        let mut junk = HeaderMap::new();
        junk.insert("x-forwarded-for", HeaderValue::from_static("172.70.1.1"));
        junk.insert("cf-connecting-ip", HeaderValue::from_static("not-an-ip"));
        trust_edge_client(&mut junk);
        assert_eq!(junk["x-forwarded-for"], "172.70.1.1");
    }

    #[test]
    fn dev_cookies_drop_secure_but_a_samesite_none_one() {
        assert_eq!(
            super::without_secure("sid=1; Max-Age=60; Path=/; HttpOnly; Secure; SameSite=Lax"),
            "sid=1; Max-Age=60; Path=/; HttpOnly; SameSite=Lax"
        );
        let none = "sid=1; Secure; SameSite=None";
        assert_eq!(super::without_secure(none), none);
        assert_eq!(
            super::without_secure("secure=1; Path=/"),
            "secure=1; Path=/"
        );
    }

    #[test]
    fn a_secret_never_prints() {
        assert_eq!(
            format!("{:?}", Secret("hunter2".to_owned())),
            "Secret(<redacted>)"
        );
    }
}
