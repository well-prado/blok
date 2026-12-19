//! `password/verify@1`: whether a password matches its stored `scrypt$<salt>$<hex>` hash (from
//! `password/hash@1` or `@blok/auth`), compared in constant time. Answers `{valid}`; a stored
//! value in no known format fails with `hash_unknown`, since that is a data problem, not a
//! wrong password.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

use super::SystemDeps;
use super::password_hash::derive;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, decode, slow_node, text};

pub const ID: &str = "password/verify@1";

/// Input `{password, hash}`; output `{valid}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Checks a password against its stored hash (scrypt, from password/hash@1 or @blok/auth).",
            "input": { "type": "object", "additionalProperties": false, "required": ["password", "hash"],
                "properties": {
                    "password": { "type": "string", "maxLength": 1024 },
                    "hash": { "type": "string" }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["valid"],
                "properties": { "valid": { "type": "boolean" } } },
            "errors": ["hash_unknown"],
            "errorMeanings": { "hash_unknown": "The stored hash is in no format this node reads (expected scrypt$<salt>$<hex>)." }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(slow_node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let stored = text(input, "hash");
    let parts: Vec<&str> = stored.split('$').collect();
    let expected = match parts.as_slice() {
        ["scrypt", salt, hex] if !salt.is_empty() => decode(hex, "hex").map(|k| (*salt, k)),
        _ => None,
    };
    let Some((salt, expected)) = expected.filter(|(_, k)| k.len() == 32) else {
        return Err(call.fail(
            "hash_unknown",
            "The stored hash is not scrypt$<salt>$<hex>.",
        ));
    };
    let actual = derive(text(input, "password"), salt, 14, call)?;
    let valid = bool::from(actual.as_slice().ct_eq(expected.as_slice()));
    Ok(json!({ "valid": valid }))
}
