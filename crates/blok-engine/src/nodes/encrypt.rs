//! `crypto/encrypt@1`: encrypts a text with AES-256-GCM under the `key` connection's current key
//! (field `secret`: 32 bytes as 64 hex digits or base64) and its id (field `kid`, `k1` when
//! unset): a CPF, a TOTP secret, an OAuth refresh token kept in a column. The output
//! `ciphertext` is `<kid>.<base64url(nonce ‖ ciphertext ‖ tag)>`, so `crypto/decrypt@1` finds
//! the key it needs after a rotation. `aad` binds the text to a context (the row's id): decrypt
//! must give the same one.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use ring::aead;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, decode, node, text};
use crate::stdlib_tokens::{b64_decode, b64url, b64url_decode, field, random, secret};

pub const ID: &str = "crypto/encrypt@1";

/// Input `{plaintext, aad?}` and connection `key` (`secret`, `kid`); output `{ciphertext, kid}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Encrypts a text with AES-256-GCM under the `key` connection's key; the result names the key id for rotation.",
            "input": { "type": "object", "additionalProperties": false, "required": ["plaintext"],
                "properties": {
                    "plaintext": { "type": "string" },
                    "aad": { "type": "string", "default": "", "description": "Context bound to the text (a row id); decrypt must give the same." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["ciphertext", "kid"],
                "properties": {
                    "ciphertext": { "type": "string", "description": "<kid>.<base64url(nonce|ciphertext|tag)>" },
                    "kid": { "type": "string" }
                } },
            "connections": { "key": { "provider": "secret" } },
            "errors": ["key_missing", "key_invalid", "random_unavailable"],
            "errorMeanings": {
                "key_missing": "The step's `key` connection has no `secret` field.",
                "key_invalid": "The key is not 32 bytes (64 hex digits or base64), or its `kid` holds characters other than letters, digits, - and _.",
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
    let kid = field(call, "kid").unwrap_or("k1");
    if !valid_kid(kid) {
        return Err(call.fail(
            "key_invalid",
            "The key's `kid` may hold letters, digits, - and _ only.",
        ));
    }
    let key = aes_key(secret(call)?, call)?;
    let nonce = random(aead::NONCE_LEN, call)?;
    let mut sealed = text(input, "plaintext").as_bytes().to_vec();
    let nonce_value = aead::Nonce::try_assume_unique_for_key(&nonce)
        .map_err(|_| BlokError::unexpected("bad nonce length", ID))?;
    key.seal_in_place_append_tag(
        nonce_value,
        aead::Aad::from(text(input, "aad").as_bytes()),
        &mut sealed,
    )
    .map_err(|_| BlokError::unexpected("AES-GCM sealing failed", ID))?;
    let mut out = nonce;
    out.extend_from_slice(&sealed);
    Ok(json!({ "ciphertext": format!("{kid}.{}", b64url(&out)), "kid": kid }))
}

/// Whether a key id can sit before the `.` of a ciphertext.
pub(crate) fn valid_kid(kid: &str) -> bool {
    !kid.is_empty()
        && kid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// An AES-256-GCM key from 64 hex digits or the base64 (url or not) of 32 bytes.
pub(crate) fn aes_key(text: &str, call: &Call<'_>) -> Result<aead::LessSafeKey, BlokError> {
    let text = text.trim();
    let bytes = [
        decode(&text.to_ascii_lowercase(), "hex"),
        b64_decode(text),
        b64url_decode(text),
    ]
    .into_iter()
    .flatten()
    .find(|b| b.len() == 32)
    .ok_or_else(|| {
        call.fail(
            "key_invalid",
            "The key must be 32 bytes: 64 hex digits or base64.",
        )
    })?;
    let unbound = aead::UnboundKey::new(&aead::AES_256_GCM, &bytes)
        .map_err(|_| call.fail("key_invalid", "The key is not an AES-256 key."))?;
    Ok(aead::LessSafeKey::new(unbound))
}
