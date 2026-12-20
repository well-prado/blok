//! `otp/totp-verify@1`: whether a code from an authenticator app is the TOTP (RFC 6238) of the
//! user's secret now, give or take `window` periods of clock drift. Every candidate in the window
//! is computed and compared in constant time. It answers `{valid, step, reason}`: store `step`
//! and pass it back as `lastStep` next time, so a code already used is refused (`replayed`).
//!
//! The secret is the user's own (stored encrypted, read back with `crypto/decrypt@1`), so it is
//! an input, unlike the project keys the other token nodes read from their connection.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use ring::hmac;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, int, node, opt_text, text};
use crate::stdlib_tokens::{base32_decode, hotp, now_s, now_schema};

pub const ID: &str = "otp/totp-verify@1";

/// Input `{secret, code, window?, lastStep?, algorithm?, digits?, period?, now?}`; output
/// `{valid, step, reason}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Checks a TOTP code (2FA) against the user's base32 secret, with a drift window and replay protection.",
            "input": { "type": "object", "additionalProperties": false, "required": ["secret", "code"],
                "properties": {
                    "secret": { "type": "string", "description": "The user's base32 secret (from otp/totp-setup@1)." },
                    "code": { "type": "string" },
                    "window": { "type": "integer", "minimum": 0, "maximum": 10, "default": 1, "description": "Periods accepted before and after now." },
                    "lastStep": { "type": ["integer", "null"], "description": "The step of the last code accepted: it and older ones are refused." },
                    "algorithm": { "type": "string", "enum": ["SHA1", "SHA256", "SHA512"], "default": "SHA1" },
                    "digits": { "type": "integer", "enum": [6, 8], "default": 6 },
                    "period": { "type": "integer", "minimum": 15, "maximum": 300, "default": 30 },
                    "now": now_schema()
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["valid", "step", "reason"],
                "properties": {
                    "valid": { "type": "boolean" },
                    "step": { "type": ["integer", "null"], "description": "The time step the code matched: store it as the next lastStep." },
                    "reason": { "type": ["string", "null"], "description": "Why not: malformed, invalid_signature or replayed; null when valid." }
                } },
            "errors": ["invalid_secret"],
            "errorMeanings": { "invalid_secret": "`secret` is not base32 (or is empty)." }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let key = base32_decode(text(input, "secret"))
        .filter(|k| !k.is_empty())
        .ok_or_else(|| call.fail("invalid_secret", "`secret` is not base32."))?;
    let digits = u32::try_from(int(input, "digits", 6)).unwrap_or(6);
    let code = text(input, "code").replace([' ', '-'], "");
    if code.len() != digits as usize || !code.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(answer(None, Some("malformed")));
    }
    let algorithm = match opt_text(input, "algorithm") {
        Some("SHA256") => hmac::HMAC_SHA256,
        Some("SHA512") => hmac::HMAC_SHA512,
        _ => hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
    };
    let period = int(input, "period", 30).max(1);
    let now = now_s(input, call).div_euclid(period);
    let window = int(input, "window", 1).clamp(0, 10);
    let mut matched = None;
    for step in (now - window).max(0)..=now + window {
        let counter = u64::try_from(step).unwrap_or_default();
        let candidate = hotp(&key, counter, digits, algorithm);
        if bool::from(candidate.as_bytes().ct_eq(code.as_bytes())) && matched.is_none() {
            matched = Some(step);
        }
    }
    let last = input.get("lastStep").and_then(Value::as_i64);
    Ok(match matched {
        Some(step) if last.is_some_and(|l| step <= l) => answer(None, Some("replayed")),
        Some(step) => answer(Some(step), None),
        None => answer(None, Some("invalid_signature")),
    })
}

fn answer(step: Option<i64>, reason: Option<&str>) -> Value {
    json!({ "valid": step.is_some(), "step": step, "reason": reason })
}
