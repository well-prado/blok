//! `/__blok/*` without a sign-in (`blokctl dev`): it reads runs, signals and resumes them, so only
//! this machine's own pages and programs may use it (BLOK-432). Any site open in the browser can
//! send requests to `localhost`, and with DNS rebinding (a name of its own that starts to resolve
//! to 127.0.0.1) read the answers too. The `Host` tells the second, the `Origin` the first.

use std::net::IpAddr;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Request, State};
use axum::http::uri::Authority;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;

/// Names besides this machine's that may be used (`BLOK_DEV_ALLOWED_HOSTS`), in lower case.
#[derive(Clone, Debug, Default)]
pub struct AllowedHosts(Arc<[String]>);

impl AllowedHosts {
    /// A comma-separated list of host names, without ports.
    #[must_use]
    pub fn parse(list: &str) -> Self {
        let names = list.split(',').map(|n| n.trim().to_ascii_lowercase());
        Self(names.filter(|n| !n.is_empty()).collect())
    }

    fn names(&self, host: &str) -> bool {
        self.0.iter().any(|name| name == host)
    }
}

/// Middleware: refuses a `/__blok` request that another site's page sent, or that came under a
/// name which is not this machine's. Every other path passes.
pub(crate) async fn guard(
    State(allowed): State<AllowedHosts>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path();
    if path != "/__blok" && !path.starts_with("/__blok/") {
        return next.run(req).await;
    }
    // HTTP/2 has no Host: the authority is in the address.
    let authority =
        text(req.headers(), header::HOST).or_else(|| req.uri().authority().map(Authority::as_str));
    if let Some(name) = authority.map(host_name)
        && !(reaches_no_name(&name) || allowed.names(&name))
    {
        return refuse(
            "forbidden_host",
            &format!(
                "/__blok without a sign-in does not answer under the name \"{name}\". Open it on localhost, or start `blokctl dev` with BLOK_DEV_ALLOWED_HOSTS={name}."
            ),
        );
    }
    if from_another_site(&req, authority, &allowed) {
        return refuse(
            "cross_origin_request",
            "A page on another site sent this request. A page of yours on another name needs that name in BLOK_DEV_ALLOWED_HOSTS.",
        );
    }
    next.run(req).await
}

fn from_another_site(req: &Request, authority: Option<&str>, allowed: &AllowedHosts) -> bool {
    if req.headers().contains_key(header::ORIGIN) {
        // One that is not text is not one of ours.
        let origin = text(req.headers(), header::ORIGIN).unwrap_or("null");
        let host = origin.split_once("://").map_or("", |(_, host)| host);
        let name = host_name(host);
        let same = authority.is_some_and(|a| a.eq_ignore_ascii_case(host));
        return !(same || loopback(&name) || allowed.names(&name));
    }
    // A link to Studio from another site is a GET with no Origin, and its page cannot read the
    // answer; a browser that hides the Origin of a write still says where it came from.
    let write = ![Method::GET, Method::HEAD].contains(req.method());
    write
        && req
            .headers()
            .get("sec-fetch-site")
            .is_some_and(|site| site == "cross-site")
}

/// The host of `host[:port]`, in lower case, an IPv6 address without its brackets.
fn host_name(authority: &str) -> String {
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => authority.split(':').next().unwrap_or_default(),
    };
    host.trim_end_matches('.').to_ascii_lowercase()
}

/// Whether `host` cannot be rebound: no DNS answer decides where an address or `localhost` goes.
fn reaches_no_name(host: &str) -> bool {
    loopback(host) || host.parse::<IpAddr>().is_ok()
}

fn loopback(host: &str) -> bool {
    host == "localhost"
        || host.ends_with(".localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn text(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name)?.to_str().ok()
}

fn refuse(error: &str, message: &str) -> Response {
    let body = json!({ "error": error, "message": message });
    (StatusCode::FORBIDDEN, Json(body)).into_response()
}
