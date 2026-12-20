//! What the token and signature nodes share (`jwt/*`, `otp/*`, `crypto/encrypt|decrypt`,
//! `url/sign|verify`, `webhook/*`): the step's `key` connection, the current time, base32,
//! base64url, HOTP and percent-encoding.
//!
//! Keys always come from the step's `key` connection, never from the input: `secret` (the current
//! key), `kid` (its id, for rotation), `previous` (older keys still accepted by the verifying
//! nodes, separated by spaces or commas; `crypto/decrypt@1` takes `kid:key` pairs there),
//! `privateKey` / `publicKey` (PEM) and `jwks` (a JSON Web Key Set) for `jwt/*`.
//!
//! The verifying nodes answer `{valid, reason}` rather than fail, as `crypto/hmac-verify@1`
//! answers `{valid}`: the workflow decides what a bad token does (usually a `fail` with 401).
//! Their reasons are one vocabulary: `malformed`, `invalid_signature`, `expired`,
//! `not_yet_valid`, `wrong_issuer`, `wrong_audience`, `unsupported_algorithm`, `replayed`.
//! Only a missing or unusable key fails the step (`key_missing`, `key_invalid`), since that is
//! the project's configuration, not the caller's token.

use std::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use blok_domain::BlokError;
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Value, json};

use crate::stdlib::Call;

/// The schema of the `now` input the time-bound nodes take.
pub(crate) fn now_schema() -> Value {
    json!({ "type": "integer", "minimum": 0,
        "description": "Unix seconds to treat as now (tests, replays of old events); the engine's clock by default. Never wire it from a request." })
}

/// The input's `now` (unix seconds), or the engine's clock.
pub(crate) fn now_s(input: &Value, call: &Call<'_>) -> i64 {
    input
        .get("now")
        .and_then(Value::as_i64)
        .unwrap_or_else(|| i64::try_from(call.now_ms / 1000).unwrap_or(i64::MAX))
}

/// A field of the step's `key` connection, `None` when missing or empty.
pub(crate) fn field<'a>(call: &'a Call<'_>, name: &str) -> Option<&'a str> {
    call.connections
        .get("key")
        .and_then(|fields| fields.get(name))
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
}

/// The `key` connection's `secret`, or `key_missing`.
pub(crate) fn secret<'a>(call: &'a Call<'_>) -> Result<&'a str, BlokError> {
    field(call, "secret").ok_or_else(|| missing(call, "secret"))
}

/// `key_missing`, naming the field the step's `key` connection lacks.
pub(crate) fn missing(call: &Call<'_>, name: &str) -> BlokError {
    call.fail(
        "key_missing",
        format!(
            "Give the step a \"key\" connection with a \"{name}\" field (connect: {{ \"key\": \"<name>\" }})."
        ),
    )
}

/// The current `secret` then every `previous` one: the secrets a verifying node accepts.
pub(crate) fn secrets<'a>(call: &'a Call<'_>) -> Result<Vec<&'a str>, BlokError> {
    let mut all = vec![secret(call)?];
    all.extend(split_list(field(call, "previous").unwrap_or_default()));
    Ok(all)
}

/// A list of keys separated by spaces, commas or new lines.
pub(crate) fn split_list(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
}

/// `n` random bytes, or `random_unavailable`.
pub(crate) fn random(n: usize, call: &Call<'_>) -> Result<Vec<u8>, BlokError> {
    let mut bytes = vec![0_u8; n];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| call.fail("random_unavailable", "The random source failed."))?;
    Ok(bytes)
}

pub(crate) fn b64url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub(crate) fn b64url_decode(text: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(text.trim_end_matches('=')).ok()
}

pub(crate) fn b64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

pub(crate) fn b64_decode(text: &str) -> Option<Vec<u8>> {
    STANDARD.decode(text).ok()
}

/// HMAC-SHA256 of `message` under `secret` (its UTF-8 bytes), as base64url.
pub(crate) fn hmac_b64url(secret: &[u8], message: &[u8]) -> String {
    b64url(hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, secret), message).as_ref())
}

/// Whether `tag` is the HMAC-SHA256 of `message` under `secret`, in constant time.
pub(crate) fn hmac_ok(secret: &[u8], message: &[u8], tag: &[u8]) -> bool {
    hmac::verify(&hmac::Key::new(hmac::HMAC_SHA256, secret), message, tag).is_ok()
}

const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// RFC 4648 base32 without padding (what authenticator apps read).
pub(crate) fn base32(bytes: &[u8]) -> String {
    let mut out = String::new();
    let (mut buffer, mut bits) = (0_u32, 0_u32);
    for byte in bytes {
        buffer = (buffer << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(char::from(BASE32[((buffer >> bits) & 31) as usize]));
        }
    }
    if bits > 0 {
        out.push(char::from(BASE32[((buffer << (5 - bits)) & 31) as usize]));
    }
    out
}

/// Base32 back to bytes: case, spaces, dashes and padding ignored; `None` for another letter.
pub(crate) fn base32_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut buffer, mut bits) = (0_u32, 0_u32);
    for c in text.chars().filter(|c| !matches!(c, ' ' | '-' | '=')) {
        let upper = u8::try_from(c.to_ascii_uppercase()).ok()?;
        let value = BASE32.iter().position(|b| *b == upper)?;
        buffer = (buffer << 5) | u32::try_from(value).ok()?;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((buffer >> bits) & 0xff).ok()?);
        }
    }
    Some(out)
}

/// The HOTP code (RFC 4226) of `counter` under `key`, `digits` long.
pub(crate) fn hotp(key: &[u8], counter: u64, digits: u32, algorithm: hmac::Algorithm) -> String {
    let tag = hmac::sign(&hmac::Key::new(algorithm, key), &counter.to_be_bytes());
    let tag = tag.as_ref();
    let offset = usize::from(tag.last().copied().unwrap_or_default() & 0x0f);
    let word = tag
        .get(offset..offset + 4)
        .and_then(|b| <[u8; 4]>::try_from(b).ok())
        .map_or(0, u32::from_be_bytes)
        & 0x7fff_ffff;
    let code = u64::from(word) % 10_u64.pow(digits);
    format!("{code:0width$}", width = digits as usize)
}

/// RFC 3986 percent-encoding: everything but unreserved characters.
pub(crate) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// Percent-decoding of a query part (`+` read as a space), `None` when not UTF-8.
pub(crate) fn unescape(text: &str) -> Option<String> {
    decode_percent(text, true)
}

/// Percent-decoding of a path (`+` kept), `None` when not UTF-8.
pub(crate) fn unescape_path(text: &str) -> Option<String> {
    decode_percent(text, false)
}

fn decode_percent(text: &str, plus_is_space: bool) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        let hex = bytes
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match (b, hex) {
            (b'%', Some(byte)) => {
                out.push(byte);
                i += 3;
            }
            (b'+', _) if plus_is_space => {
                out.push(b' ');
                i += 1;
            }
            _ => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base32_round_trips_rfc_4648_vectors() {
        let cases = [
            ("", ""),
            ("f", "MY"),
            ("fo", "MZXQ"),
            ("foobar", "MZXW6YTBOI"),
        ];
        for (plain, coded) in cases {
            assert_eq!(base32(plain.as_bytes()), coded);
            assert_eq!(base32_decode(coded), Some(plain.as_bytes().to_vec()));
        }
        assert_eq!(base32_decode("mzxw 6ytb-oi=="), Some(b"foobar".to_vec()));
        assert_eq!(base32_decode("MZ1"), None);
    }

    #[test]
    fn hotp_matches_rfc_4226() {
        let codes = ["755224", "287082", "359152", "969429", "338314"];
        for (counter, code) in codes.iter().enumerate() {
            let got = hotp(
                b"12345678901234567890",
                counter as u64,
                6,
                hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
            );
            assert_eq!(&got, code);
        }
    }

    #[test]
    fn percent_encoding_round_trips() {
        assert_eq!(escape("a b/é"), "a%20b%2F%C3%A9");
        assert_eq!(unescape("a%20b%2F%C3%A9+c").as_deref(), Some("a b/é c"));
        assert_eq!(unescape("%zz").as_deref(), Some("%zz"));
    }
}
