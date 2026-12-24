//! `crypto/decrypt@1`: the text `crypto/encrypt@1` encrypted. The ciphertext's `<kid>.` prefix
//! picks the key from the `key` connection: its current `secret` (id `kid`, `k1` when unset), or
//! an older one listed in `previous` as `kid:key` pairs separated by spaces or commas
//! (`k1:<64 hex> k0:<base64>`), so data encrypted before a rotation still reads. `current` tells
//! whether the current key was used: when false, encrypt it again and store the new value.
//! A tampered text, a wrong key or a different `aad` fail with `decrypt_failed`.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use ring::aead;
use serde_json::{Value, json};

use super::SystemDeps;
use super::encrypt::aes_key;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, text};
use crate::stdlib_tokens::{b64url_decode, field, secret, split_list};

pub const ID: &str = "crypto/decrypt@1";

/// Input `{ciphertext, aad?}` and connection `key` (`secret`, `kid`, `previous`); output
/// `{plaintext, kid, current}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Decrypts a crypto/encrypt@1 text (AES-256-GCM) with the current or a previous key of the `key` connection.",
            "input": { "type": "object", "additionalProperties": false, "required": ["ciphertext"],
                "properties": {
                    "ciphertext": { "type": "string" },
                    "aad": { "type": "string", "default": "" }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["plaintext", "kid", "current"],
                "properties": {
                    "plaintext": { "type": "string" },
                    "kid": { "type": "string" },
                    "current": { "type": "boolean", "description": "False when an older key was used: encrypt it again." }
                } },
            "connections": { "key": { "provider": "secret" } },
            "errors": ["key_missing", "key_invalid", "key_unknown", "decrypt_failed"],
            "errorMeanings": {
                "key_missing": "The step's `key` connection has no `secret` field.",
                "key_invalid": "The key is not 32 bytes (64 hex digits or base64), or `previous` is not `kid:key` pairs.",
                "key_unknown": "The ciphertext names a key id that is neither `kid` nor in `previous`.",
                "decrypt_failed": "The ciphertext is malformed or was changed, or the key or `aad` is not the one it was encrypted with."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let (plaintext, kid, current) = open_as(text(input, "ciphertext"), text(input, "aad"), call)?;
    Ok(json!({ "plaintext": plaintext, "kid": kid, "current": current }))
}

/// The text `ciphertext` holds, for `call`'s `key` connection.
pub(crate) fn open(ciphertext: &str, aad: &str, call: &Call<'_>) -> Result<String, BlokError> {
    open_as(ciphertext, aad, call).map(|(plain, ..)| plain)
}

/// [`open`], with the id of the key that opened it and whether that is the current one.
fn open_as<'a>(
    ciphertext: &'a str,
    aad: &str,
    call: &Call<'_>,
) -> Result<(String, &'a str, bool), BlokError> {
    let failed = || call.fail("decrypt_failed", "The ciphertext could not be decrypted.");
    let (kid, body) = ciphertext
        .trim()
        .split_once('.')
        .ok_or_else(failed)?;
    let (key_text, current) = key_for(kid, call)?;
    let key = aes_key(key_text, call)?;
    let mut bytes = b64url_decode(body).ok_or_else(failed)?;
    if bytes.len() < aead::NONCE_LEN + aead::AES_256_GCM.tag_len() {
        return Err(failed());
    }
    let mut sealed = bytes.split_off(aead::NONCE_LEN);
    let nonce = aead::Nonce::try_assume_unique_for_key(&bytes).map_err(|_| failed())?;
    let plain = key
        .open_in_place(
            nonce,
            aead::Aad::from(aad.as_bytes()),
            &mut sealed,
        )
        .map_err(|_| failed())?;
    let plaintext = String::from_utf8(plain.to_vec()).map_err(|_| failed())?;
    Ok((plaintext, kid, current))
}

/// The key text named `kid`, and whether it is the current one.
fn key_for<'a>(kid: &str, call: &'a Call<'_>) -> Result<(&'a str, bool), BlokError> {
    let current = secret(call)?;
    if field(call, "kid").unwrap_or("k1") == kid {
        return Ok((current, true));
    }
    for pair in split_list(field(call, "previous").unwrap_or_default()) {
        let (id, key) = pair.split_once(':').ok_or_else(|| {
            call.fail(
                "key_invalid",
                "`previous` holds `kid:key` pairs separated by spaces or commas.",
            )
        })?;
        if id == kid {
            return Ok((key, false));
        }
    }
    Err(call.fail(
        "key_unknown",
        format!("No key with id \"{kid}\" in the `key` connection."),
    ))
}
