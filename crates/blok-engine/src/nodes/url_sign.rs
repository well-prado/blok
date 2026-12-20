//! `url/sign@1`: a link that works until `expiresIn` seconds from now and cannot be changed
//! (a download, an invite, a magic link). It appends `expires=<unix seconds>` and
//! `signature=<base64url HMAC-SHA256>` under the `key` connection's `secret`. The signature
//! covers the path and every query parameter, not the scheme and host, so `url/verify@1` checks
//! it from the full link or from a route's path and `${request.query}`.
//!
//! What is signed: the percent-decoded path, a new line, then the query's pairs, each name and
//! value decoded and percent-encoded again (RFC 3986), sorted and joined with `&`.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, int, node, text};
use crate::stdlib_tokens::{
    escape, hmac_b64url, now_s, now_schema, secret, unescape, unescape_path,
};

pub const ID: &str = "url/sign@1";

/// Input `{url, expiresIn, now?}` and connection `key`; output `{url, expiresAt, signature}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Signs a link with an expiry (download, invite, magic link): appends expires and an HMAC signature; check it with url/verify@1.",
            "input": { "type": "object", "additionalProperties": false, "required": ["url", "expiresIn"],
                "properties": {
                    "url": { "type": "string", "minLength": 1, "description": "An absolute URL or a path, with or without a query." },
                    "expiresIn": { "type": "integer", "minimum": 1, "maximum": 31_536_000, "description": "Seconds the link works." },
                    "now": now_schema()
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["url", "expiresAt", "signature"],
                "properties": {
                    "url": { "type": "string" },
                    "expiresAt": { "type": "integer", "description": "Unix seconds." },
                    "signature": { "type": "string" }
                } },
            "connections": { "key": { "provider": "secret" } },
            "errors": ["key_missing", "invalid_url"],
            "errorMeanings": {
                "key_missing": "The step's `key` connection has no `secret` field.",
                "invalid_url": "The URL already has an `expires` or `signature` parameter, or is not valid percent-encoded UTF-8."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let key = secret(call)?;
    let invalid = || call.fail("invalid_url", "The URL is not valid percent-encoded UTF-8.");
    let url = text(input, "url").trim();
    let (url, fragment) = url
        .split_once('#')
        .map_or((url, None), |(u, f)| (u, Some(f)));
    let parts = split_url(url);
    let mut pairs = parse_query(parts.query).ok_or_else(invalid)?;
    if pairs
        .iter()
        .any(|(k, _)| k == "expires" || k == "signature")
    {
        return Err(call.fail(
            "invalid_url",
            "The URL already has an expires or signature parameter.",
        ));
    }
    let expires = now_s(input, call).saturating_add(int(input, "expiresIn", 1));
    pairs.push(("expires".to_owned(), expires.to_string()));
    let path = unescape_path(parts.path).ok_or_else(invalid)?;
    let signature = hmac_b64url(key.as_bytes(), canonical(&path, &pairs).as_bytes());
    let joiner = if parts.query.is_empty() { "" } else { "&" };
    let signed = format!(
        "{}{}?{}{joiner}expires={expires}&signature={signature}{}",
        parts.origin,
        parts.path,
        parts.query,
        fragment.map(|f| format!("#{f}")).unwrap_or_default()
    );
    Ok(json!({ "url": signed, "expiresAt": expires, "signature": signature }))
}

/// A URL's `scheme://host` (empty for a path), path and query (without `?`).
pub(crate) struct UrlParts<'a> {
    pub(crate) origin: &'a str,
    pub(crate) path: &'a str,
    pub(crate) query: &'a str,
}

pub(crate) fn split_url(url: &str) -> UrlParts<'_> {
    let after_scheme = url.find("://").map_or(0, |i| i + 3);
    let path_at = if after_scheme == 0 {
        0
    } else {
        url.get(after_scheme..)
            .and_then(|rest| rest.find(['/', '?']))
            .map_or(url.len(), |i| after_scheme + i)
    };
    let (origin, rest) = url.split_at(path_at);
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    UrlParts {
        origin,
        path: if path.is_empty() { "/" } else { path },
        query,
    }
}

/// A query string's decoded pairs, `None` when one is not UTF-8.
pub(crate) fn parse_query(query: &str) -> Option<Vec<(String, String)>> {
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            Some((unescape(k)?, unescape(v)?))
        })
        .collect()
}

/// The text a signed link's signature covers (`signature` itself left out).
pub(crate) fn canonical(path: &str, pairs: &[(String, String)]) -> String {
    let mut encoded: Vec<String> = pairs
        .iter()
        .filter(|(k, _)| k != "signature")
        .map(|(k, v)| format!("{}={}", escape(k), escape(v)))
        .collect();
    encoded.sort();
    format!("{path}\n{}", encoded.join("&"))
}
