//! `crypto/hmac-verify@1`: checks a signature a caller sent (a PSP's webhook header) against the
//! HMAC of the text under the step's `key` connection, in constant time. Answers `{valid}` so
//! the workflow decides what a bad signature does (usually a `fail` with 401).

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use ring::hmac;
use serde_json::{Value, json};

use super::SystemDeps;
use super::hmac::key;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, decode, encodings, node, opt_text, text};

pub const ID: &str = "crypto/hmac-verify@1";

/// Input `{value, signature, algorithm?, encoding?, prefix?}` and connection `key`; output
/// `{valid}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Checks an HMAC-SHA256/512 signature (a webhook's) in constant time under the `key` connection's secret.",
            "input": { "type": "object", "additionalProperties": false, "required": ["value", "signature"],
                "properties": {
                    "value": { "type": "string" },
                    "signature": { "type": "string" },
                    "algorithm": { "type": "string", "enum": ["sha256", "sha512"], "default": "sha256" },
                    "encoding": encodings(),
                    "prefix": { "type": "string", "default": "", "description": "Taken off the signature first, like \"sha256=\"." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["valid"],
                "properties": { "valid": { "type": "boolean" } } },
            "connections": { "key": { "provider": "secret" } },
            "errors": ["key_missing"],
            "errorMeanings": { "key_missing": "The step's `key` connection has no `secret` field." }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let key = key(input, call)?;
    let given = text(input, "signature").trim();
    let given = given.strip_prefix(text(input, "prefix")).unwrap_or(given);
    let encoding = opt_text(input, "encoding").unwrap_or("hex");
    let given = if encoding == "hex" {
        decode(&given.to_ascii_lowercase(), encoding)
    } else {
        decode(given, encoding)
    };
    let valid =
        given.is_some_and(|tag| hmac::verify(&key, text(input, "value").as_bytes(), &tag).is_ok());
    Ok(json!({ "valid": valid }))
}
