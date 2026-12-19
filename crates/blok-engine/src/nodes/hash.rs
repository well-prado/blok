//! `crypto/hash@1`: the SHA-256, SHA-384 or SHA-512 digest of a text, in hex, base64 or
//! base64url: a refresh token's stored form, an `ETag`, a content fingerprint, a dedupe key.
//! Not for passwords: `password/hash@1` is slow on purpose, a digest is not.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use ring::digest;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, encode, encodings, node, opt_text, text};

pub const ID: &str = "crypto/hash@1";

/// Input `{value, algorithm?, encoding?}`; output `{hash}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Hashes a text with SHA-256/384/512 (hex, base64 or base64url); not for passwords.",
            "input": { "type": "object", "additionalProperties": false, "required": ["value"],
                "properties": {
                    "value": { "type": "string" },
                    "algorithm": { "type": "string", "enum": ["sha256", "sha384", "sha512"], "default": "sha256" },
                    "encoding": encodings()
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["hash"],
                "properties": { "hash": { "type": "string" } } }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

#[allow(clippy::unnecessary_wraps)] // a standard node's function has this signature (stdlib::Run)
fn run(input: &Value, _call: &Call<'_>) -> Result<Value, BlokError> {
    let algorithm = match opt_text(input, "algorithm") {
        Some("sha384") => &digest::SHA384,
        Some("sha512") => &digest::SHA512,
        _ => &digest::SHA256,
    };
    let sum = digest::digest(algorithm, text(input, "value").as_bytes());
    let encoding = opt_text(input, "encoding").unwrap_or("hex");
    let hash = encode(sum.as_ref(), encoding).unwrap_or_default();
    Ok(json!({ "hash": hash }))
}
