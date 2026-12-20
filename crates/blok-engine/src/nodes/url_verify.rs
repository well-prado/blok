//! `url/verify@1`: whether a link `url/sign@1` made is unchanged and not expired, under the `key`
//! connection's `secret` or one of its `previous` secrets. Give the link whole (`url`) or, in a
//! route, its `path` and `${request.query}` (`query`). Answers `{valid, reason, expiresAt}`
//! (reasons `malformed`, `invalid_signature`, `expired`), so the workflow decides the answer.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Map, Value, json};
use subtle::ConstantTimeEq;

use super::SystemDeps;
use super::url_sign::{canonical, parse_query, split_url};
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, opt_text};
use crate::stdlib_tokens::{hmac_b64url, now_s, now_schema, secrets, unescape_path};

pub const ID: &str = "url/verify@1";

/// Input `{url?, path?, query?, now?}` and connection `key`; output `{valid, reason, expiresAt}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Checks a url/sign@1 link's signature and expiry, from the whole URL or a route's path and query.",
            "input": { "type": "object", "additionalProperties": false,
                "properties": {
                    "url": { "type": "string", "description": "The signed link (absolute or a path with its query)." },
                    "path": { "type": "string", "description": "Instead of url: the path the link was signed with." },
                    "query": { "type": "object", "description": "With path: the query parameters (${request.query})." },
                    "now": now_schema()
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["valid", "reason", "expiresAt"],
                "properties": {
                    "valid": { "type": "boolean" },
                    "reason": { "type": ["string", "null"], "description": "malformed, invalid_signature or expired; null when valid." },
                    "expiresAt": { "type": ["integer", "null"] }
                } },
            "connections": { "key": { "provider": "secret" } },
            "errors": ["key_missing", "invalid_input"],
            "errorMeanings": {
                "key_missing": "The step's `key` connection has no `secret` field.",
                "invalid_input": "Neither `url` nor `path` was given."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let keys = secrets(call)?;
    let Some((path, pairs)) = link(input, call)? else {
        return Ok(answer(Some("malformed"), None));
    };
    let find = |name: &str| {
        pairs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    let (Some(signature), Some(expires)) = (find("signature"), find("expires")) else {
        return Ok(answer(Some("malformed"), None));
    };
    let Ok(expires_at) = expires.parse::<i64>() else {
        return Ok(answer(Some("malformed"), None));
    };
    let message = canonical(&path, &pairs);
    let mut valid = false;
    for key in keys {
        let expected = hmac_b64url(key.as_bytes(), message.as_bytes());
        valid |= bool::from(expected.as_bytes().ct_eq(signature.as_bytes()));
    }
    let reason = if !valid {
        Some("invalid_signature")
    } else if now_s(input, call) >= expires_at {
        Some("expired")
    } else {
        None
    };
    Ok(answer(reason, Some(expires_at)))
}

/// The decoded path and query pairs, from `url` or `path` + `query`; `None` when not UTF-8.
type Link = Option<(String, Vec<(String, String)>)>;

fn link(input: &Value, call: &Call<'_>) -> Result<Link, BlokError> {
    if let Some(url) = opt_text(input, "url") {
        let url = url.trim().split('#').next().unwrap_or_default();
        let parts = split_url(url);
        return Ok(unescape_path(parts.path).zip(parse_query(parts.query)));
    }
    let Some(path) = opt_text(input, "path") else {
        return Err(call.fail("invalid_input", "Give `url`, or `path` and `query`."));
    };
    let empty = Map::new();
    let query = input
        .get("query")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let mut pairs = Vec::new();
    for (name, value) in query {
        let values = match value {
            Value::Array(items) => items.clone(),
            other => vec![other.clone()],
        };
        for value in values {
            let text = match value {
                Value::String(s) => s,
                Value::Null => String::new(),
                other => other.to_string(),
            };
            pairs.push((name.clone(), text));
        }
    }
    Ok(unescape_path(path).map(|p| (p, pairs)))
}

fn answer(reason: Option<&str>, expires_at: Option<i64>) -> Value {
    json!({ "valid": reason.is_none(), "reason": reason, "expiresAt": expires_at })
}
