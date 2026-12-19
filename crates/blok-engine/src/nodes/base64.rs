//! `encode/base64@1`: a text to base64 or base64url, or back: a Basic auth header, a value in a
//! URL, a PSP field that wants base64. Decoding answers `invalid_base64` for text that is not
//! base64 and `not_text` when the bytes are not UTF-8 text.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, decode, encode, node, opt_text, text};

pub const ID: &str = "encode/base64@1";

/// Input `{value, mode?, alphabet?}`; output `{value}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Encodes a text to base64/base64url, or decodes it back.",
            "input": { "type": "object", "additionalProperties": false, "required": ["value"],
                "properties": {
                    "value": { "type": "string" },
                    "mode": { "type": "string", "enum": ["encode", "decode"], "default": "encode" },
                    "alphabet": { "type": "string", "enum": ["standard", "url"], "default": "standard",
                        "description": "url: base64url without padding." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["value"],
                "properties": { "value": { "type": "string" } } },
            "errors": ["invalid_base64", "not_text"],
            "errorMeanings": {
                "invalid_base64": "`value` is not base64 in that alphabet.",
                "not_text": "The decoded bytes are not UTF-8 text."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let alphabet = match opt_text(input, "alphabet") {
        Some("url") => "base64url",
        _ => "base64",
    };
    let value = text(input, "value");
    if opt_text(input, "mode") != Some("decode") {
        return Ok(json!({ "value": encode(value.as_bytes(), alphabet).unwrap_or_default() }));
    }
    let bytes = decode(value.trim(), alphabet)
        .ok_or_else(|| call.fail("invalid_base64", format!("value is not {alphabet}.")))?;
    let decoded = String::from_utf8(bytes)
        .map_err(|_| call.fail("not_text", "The decoded bytes are not UTF-8 text."))?;
    Ok(json!({ "value": decoded }))
}
