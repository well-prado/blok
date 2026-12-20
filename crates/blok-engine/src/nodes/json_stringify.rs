//! `json/stringify@1`: a value as JSON text: compact by default, indented with `pretty`, or
//! `canonical` (RFC 8785 style: no spaces, object keys sorted by UTF-16 code units at every
//! level), so the same value always gives the same bytes to sign or hash.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node};
use crate::stdlib_data::canonical;

pub const ID: &str = "json/stringify@1";

/// Input `{value, canonical?, pretty?}`; output `{text}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Writes a value as JSON text: compact, pretty, or canonical (sorted keys) for signing.",
            "input": { "type": "object", "additionalProperties": false, "required": ["value"],
                "properties": {
                    "value": { "description": "Any JSON value." },
                    "canonical": { "type": "boolean", "default": false,
                        "description": "Sorted keys and no spaces (RFC 8785 style), for signatures and hashes." },
                    "pretty": { "type": "boolean", "default": false,
                        "description": "Indented with two spaces (ignored when canonical)." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["text"],
                "properties": { "text": { "type": "string" } } }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

#[allow(clippy::unnecessary_wraps)] // a standard node's function has this signature (stdlib::Run)
fn run(input: &Value, _call: &Call<'_>) -> Result<Value, BlokError> {
    let value = input.get("value").unwrap_or(&Value::Null);
    let flag = |key: &str| input.get(key).and_then(Value::as_bool).unwrap_or(false);
    let text = if flag("canonical") {
        canonical(value)
    } else if flag("pretty") {
        serde_json::to_string_pretty(value).unwrap_or_default()
    } else {
        value.to_string()
    };
    Ok(json!({ "text": text }))
}
