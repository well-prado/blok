//! `otp/code@1`: a one-time numeric code (login by e-mail or SMS code, a phone confirmation) and
//! the form to store: `hash`, the HMAC-SHA256 (hex) of the code under the `key` connection's
//! `secret`, so a leaked table does not give away codes a 6-digit space would let anyone brute
//! force. With a `context` (the e-mail), the code signed is `<context>:<code>`, binding it to
//! that address. Check a code the user typed with `crypto/hmac-verify@1` (`value` the same text,
//! `signature` the stored hash); its expiry and attempt count are the app's columns.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use ring::hmac;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, encode, int, node, opt_text};
use crate::stdlib_tokens::{random, secret};

pub const ID: &str = "otp/code@1";

/// Input `{digits?, context?}` and connection `key`; output `{code, hash}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Makes a one-time numeric code (login by code) and its keyed hash to store; check it with crypto/hmac-verify@1.",
            "input": { "type": "object", "additionalProperties": false, "properties": {
                "digits": { "type": "integer", "minimum": 4, "maximum": 10, "default": 6 },
                "context": { "type": "string", "description": "Bound into the hash as \"<context>:<code>\" (the e-mail the code goes to)." }
            } },
            "output": { "type": "object", "additionalProperties": false, "required": ["code", "hash"],
                "properties": {
                    "code": { "type": "string", "description": "The digits to send; never store them." },
                    "hash": { "type": "string", "description": "HMAC-SHA256 hex of the code (or \"<context>:<code>\") under the key's secret." }
                } },
            "connections": { "key": { "provider": "secret" } },
            "errors": ["key_missing", "random_unavailable"],
            "errorMeanings": {
                "key_missing": "The step's `key` connection has no `secret` field.",
                "random_unavailable": "The system's random source failed; nothing was made."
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
    let digits = u32::try_from(int(input, "digits", 6).clamp(4, 10)).unwrap_or(6);
    let code = uniform_code(digits, call)?;
    let signed = match opt_text(input, "context") {
        Some(context) => format!("{context}:{code}"),
        None => code.clone(),
    };
    let tag = hmac::sign(
        &hmac::Key::new(hmac::HMAC_SHA256, key.as_bytes()),
        signed.as_bytes(),
    );
    Ok(json!({ "code": code, "hash": encode(tag.as_ref(), "hex").unwrap_or_default() }))
}

/// A code drawn uniformly from `0..10^digits` (rejection sampling, no modulo bias).
fn uniform_code(digits: u32, call: &Call<'_>) -> Result<String, BlokError> {
    let range = 10_u64.pow(digits);
    let limit = u64::MAX - (u64::MAX % range);
    loop {
        let bytes = random(8, call)?;
        let n = <[u8; 8]>::try_from(bytes.as_slice()).map_or(u64::MAX, u64::from_be_bytes);
        if n < limit {
            return Ok(format!("{:0width$}", n % range, width = digits as usize));
        }
    }
}
