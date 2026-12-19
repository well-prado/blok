//! `password/hash@1`: a password's stored form, `scrypt$<salt>$<hex>` (scrypt with N = 2^14,
//! r = 8, p = 1, 32 bytes, a fresh 16-byte salt): the format `@blok/auth` already writes, so the
//! hashes it stored verify with `password/verify@1` and the other way round.
//!
//! The password is never in the output, and `password` is a key every run log hides.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, encode, slow_node, text};

pub const ID: &str = "password/hash@1";
/// scrypt's cost: N = 2^14, r = 8, p = 1, as Node.js `scryptSync` defaults (`@blok/auth`).
const LOG_N: u8 = 14;
const LEN: usize = 32;

/// Input `{password}`; output `{hash}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Hashes a password for storage (scrypt, salted; the format @blok/auth uses).",
            "input": { "type": "object", "additionalProperties": false, "required": ["password"],
                "properties": { "password": { "type": "string", "minLength": 1, "maxLength": 1024 } } },
            "output": { "type": "object", "additionalProperties": false, "required": ["hash"],
                "properties": { "hash": { "type": "string" } } },
            "errors": ["random_unavailable"],
            "errorMeanings": { "random_unavailable": "The system's random source failed; nothing was made." }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(slow_node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let mut salt = [0_u8; 16];
    SystemRandom::new()
        .fill(&mut salt)
        .map_err(|_| call.fail("random_unavailable", "The random source failed."))?;
    let salt = encode(&salt, "hex").unwrap_or_default();
    let key = derive(text(input, "password"), &salt, LOG_N, call)?;
    Ok(json!({ "hash": format!("scrypt${salt}${}", encode(&key, "hex").unwrap_or_default()) }))
}

/// scrypt of `password` with `salt` taken as text (as `@blok/auth` does).
pub(crate) fn derive(
    password: &str,
    salt: &str,
    log_n: u8,
    call: &Call<'_>,
) -> Result<[u8; LEN], BlokError> {
    let unexpected =
        |e: &dyn std::fmt::Display| BlokError::unexpected(e.to_string(), &call.contract.id);
    let params = scrypt::Params::new(log_n, 8, 1, LEN).map_err(|e| unexpected(&e))?;
    let mut key = [0_u8; LEN];
    scrypt::scrypt(password.as_bytes(), salt.as_bytes(), &params, &mut key)
        .map_err(|e| unexpected(&e))?;
    Ok(key)
}
