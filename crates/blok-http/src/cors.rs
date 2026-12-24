//! Calls from another site's page (`"cors"` on an http trigger, BLOK-297, ADR 0065): the answer to
//! the browser's `OPTIONS` before the call, with no run and no sign-in, and the headers every
//! answer of the route carries, a refusal too, or the page could not read why.
//!
//! Never `Access-Control-Allow-Credentials`: a page of another site signs in with a token it
//! sends, not with this site's cookie.

use std::collections::BTreeMap;

use blok_domain::{HttpCors, HttpMethod};
use serde_json::Value;

use crate::handler::{HeaderValue, HttpAnswer};
use crate::signature::header_first;

type Headers = BTreeMap<String, HeaderValue>;

/// Adds to `ans` what lets the page that called read it. A header the workflow set itself stays.
pub(crate) fn stamp(cors: &HttpCors, request: &Headers, ans: &mut HttpAnswer) {
    let set = |name: &str| {
        ans.headers
            .iter()
            .any(|(n, _)| n.eq_ignore_ascii_case(name))
    };
    if set("access-control-allow-origin") {
        return;
    }
    let mut more = allowed(cors, request);
    if !more.is_empty() && !cors.expose.is_empty() && !set("access-control-expose-headers") {
        more.push(("access-control-expose-headers", cors.expose.join(", ")));
    }
    if !cors.any_origin() {
        more.push(("vary", "Origin".to_owned()));
    }
    let more = more.into_iter().map(|(n, v)| (n.to_owned(), v));
    ans.headers.extend(more);
}

/// Whether `cors` lets the page that sent `request` call.
pub(crate) fn lets_in(cors: &HttpCors, request: &Headers) -> bool {
    !allowed(cors, request).is_empty()
}

fn allowed(cors: &HttpCors, request: &Headers) -> Vec<(&'static str, String)> {
    header_first(request, "origin")
        .and_then(|origin| cors.allows(origin))
        .map(|origin| ("access-control-allow-origin", origin))
        .into_iter()
        .collect()
}

/// The answer to `OPTIONS` on a path whose routes are `routes`: what the browser may send next. A
/// method whose route has no `cors`, or a site it does not name, gets no permission.
#[must_use]
pub fn preflight(routes: &[(HttpMethod, Option<HttpCors>)], request: &Headers) -> HttpAnswer {
    let mut ans = HttpAnswer::json(204, Value::Null);
    let methods: Vec<&str> = routes.iter().map(|(method, _)| method.as_str()).collect();
    ans.headers.push((
        "allow".to_owned(),
        format!("{}, OPTIONS", methods.join(", ")),
    ));
    let vary = "Origin, Access-Control-Request-Method, Access-Control-Request-Headers";
    ans.headers.push(("vary".to_owned(), vary.to_owned()));
    let asked = header_first(request, "access-control-request-method").unwrap_or_default();
    let cors = routes
        .iter()
        .find(|(method, _)| method.as_str() == asked)
        .and_then(|(_, cors)| cors.as_ref());
    let Some(cors) = cors else { return ans };
    let mut more = allowed(cors, request);
    if more.is_empty() {
        return ans;
    }
    more.push(("access-control-allow-methods", asked.to_owned()));
    let headers = cors.headers.as_ref().map_or_else(
        || header_first(request, "access-control-request-headers").map(ToOwned::to_owned),
        |own| (!own.is_empty()).then(|| own.join(", ")),
    );
    more.extend(headers.map(|headers| ("access-control-allow-headers", headers)));
    more.push(("access-control-max-age", cors.max_age_secs().to_string()));
    ans.headers
        .extend(more.into_iter().map(|(n, v)| (n.to_owned(), v)));
    ans
}
