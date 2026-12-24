//! `crypto/hmac@1`: signs a text with HMAC-SHA256 or HMAC-SHA512 under the secret in the step's
//! `key` connection (field `secret`): an outgoing webhook's signature header, a signed link, a
//! token's tag. That secret never sits in the workflow or the run's journal. An app that keeps a
//! secret per customer gives the one it read as `secret` instead (BLOK-318).

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use ring::hmac;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, encode, encodings, node, opt_text, text};

pub const ID: &str = "crypto/hmac@1";

/// Input `{value, secret?, algorithm?, encoding?, prefix?}` and connection `key`; output `{signature}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Signs a text with HMAC-SHA256/512 under the secret of the `key` connection (webhook signatures).",
            "input": { "type": "object", "additionalProperties": false, "required": ["value"],
                "properties": {
                    "value": { "type": "string" },
                    "secret": { "type": "string", "minLength": 1, "description": "The secret as text, when the app keeps one per customer (read from its database); signs instead of the key connection, which may then be unbound." },
                    "algorithm": { "type": "string", "enum": ["sha256", "sha512"], "default": "sha256" },
                    "encoding": encodings(),
                    "prefix": { "type": "string", "default": "", "description": "Put before the signature, like \"sha256=\"." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["signature"],
                "properties": { "signature": { "type": "string" } } },
            "connections": { "key": { "provider": "secret", "optional": true } },
            "errors": ["key_missing"],
            "errorMeanings": { "key_missing": "No `secret` input and the step's `key` connection has no `secret` field." }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

/// The HMAC key of the step's `secret` input, else of its `key` connection, for this node and `crypto/hmac-verify@1`.
pub(crate) fn key(input: &Value, call: &Call<'_>) -> Result<hmac::Key, BlokError> {
    let bound = || {
        let fields = call.connections.get("key")?;
        fields.get("secret").map(String::as_str)
    };
    let secret = opt_text(input, "secret")
        .or_else(bound)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            let why = "Give the step a `secret`, or a \"key\" connection with a \"secret\" field (connect: { \"key\": \"<name>\" }).";
            call.fail("key_missing", why)
        })?;
    let algorithm = match opt_text(input, "algorithm") {
        Some("sha512") => hmac::HMAC_SHA512,
        _ => hmac::HMAC_SHA256,
    };
    Ok(hmac::Key::new(algorithm, secret.as_bytes()))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let tag = hmac::sign(&key(input, call)?, text(input, "value").as_bytes());
    let encoding = opt_text(input, "encoding").unwrap_or("hex");
    let signature = encode(tag.as_ref(), encoding).unwrap_or_default();
    Ok(json!({ "signature": format!("{}{signature}", text(input, "prefix")) }))
}
