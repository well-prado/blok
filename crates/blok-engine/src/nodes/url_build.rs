//! `url/build@1`: a URL from a base with `{name}` placeholders, the values for them and a query
//! object, every value percent-encoded: a PSP's `/customers/{id}` with a query, a link sent in an
//! e-mail. A query value that is null is left out and an array repeats its key.

use std::fmt::Write as _;
use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Map, Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, text};

pub const ID: &str = "url/build@1";

/// Input `{base, params?, query?}`; output `{url}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Builds a URL: fills {placeholders} in the base and adds a query, percent-encoding every value.",
            "input": { "type": "object", "additionalProperties": false, "required": ["base"],
                "properties": {
                    "base": { "type": "string", "description": "Like https://api.example.com/v1/customers/{id}." },
                    "params": { "type": "object" },
                    "query": { "type": "object" }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["url"],
                "properties": { "url": { "type": "string" } } },
            "errors": ["missing_param"],
            "errorMeanings": { "missing_param": "The base names a {placeholder} that params does not give." }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let empty = Map::new();
    let params = input
        .get("params")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let mut url = fill(text(input, "base"), params, call)?;
    let mut sep = if url.contains('?') { '&' } else { '?' };
    for (key, value) in input
        .get("query")
        .and_then(Value::as_object)
        .unwrap_or(&empty)
    {
        let values = match value {
            Value::Array(items) => items.iter().collect(),
            other => vec![other],
        };
        for value in values.into_iter().filter_map(scalar) {
            let _ = write!(url, "{sep}{}={}", escape(key), escape(&value));
            sep = '&';
        }
    }
    Ok(json!({ "url": url }))
}

fn fill(base: &str, params: &Map<String, Value>, call: &Call<'_>) -> Result<String, BlokError> {
    let mut out = String::with_capacity(base.len());
    let mut rest = base;
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}').map(|c| open + c) else {
            break;
        };
        let name = &rest[open + 1..close];
        let value = params.get(name).and_then(scalar).ok_or_else(|| {
            call.fail(
                "missing_param",
                format!("params has no value for {{{name}}}."),
            )
        })?;
        out.push_str(&rest[..open]);
        out.push_str(&escape(&value));
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// A string, number or boolean as text; `None` for null, objects and arrays.
fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// RFC 3986 percent-encoding: everything but unreserved characters.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}
