//! Constant-time HMAC-SHA256 webhook signature verification (`PATTERN.md`).
//!
//! Supports `standard` (Standard Webhooks), `stripe`, `github`, `blok` (`@blok/webhooks`) and
//! custom `hmac` schemes.

use std::collections::BTreeMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use blok_domain::{SignatureConfig, SignatureEncoding, SignatureScheme};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::handler::HeaderValue;

/// Maximum clock skew tolerated for timestamped webhook schemes (`standard`, `stripe`): 5 minutes.
const TOLERANCE_SECONDS: f64 = 5.0 * 60.0;
const SHA256_BLOCK_LEN: usize = 64;

/// Verifies whether `raw` carries a valid HMAC-SHA256 signature under `config`.
pub fn verify_signature(
    config: &SignatureConfig,
    raw: &[u8],
    headers: &BTreeMap<String, HeaderValue>,
    now_ms: u64,
) -> bool {
    match config.scheme {
        SignatureScheme::Standard => verify_standard(config, raw, headers, now_ms),
        SignatureScheme::Stripe => {
            verify_timestamped("stripe-signature", config, raw, headers, now_ms)
        }
        SignatureScheme::Blok => {
            verify_timestamped("x-blok-signature", config, raw, headers, now_ms)
        }
        SignatureScheme::Github => verify_simple(
            "x-hub-signature-256",
            "sha256=",
            SignatureEncoding::Hex,
            &config.secret,
            raw,
            headers,
        ),
        SignatureScheme::Hmac => verify_simple(
            config.header.as_deref().unwrap_or(""),
            config.prefix.as_deref().unwrap_or(""),
            config.encoding.unwrap_or(SignatureEncoding::Hex),
            &config.secret,
            raw,
            headers,
        ),
    }
}

fn verify_standard(
    config: &SignatureConfig,
    raw: &[u8],
    headers: &BTreeMap<String, HeaderValue>,
    now_ms: u64,
) -> bool {
    let (Some(id), Some(time), Some(given)) = (
        header_first(headers, "webhook-id"),
        header_first(headers, "webhook-timestamp"),
        header_first(headers, "webhook-signature"),
    ) else {
        return false;
    };
    if id.is_empty() || !is_recent(time, now_ms) {
        return false;
    }
    let trimmed_secret = config
        .secret
        .strip_prefix("whsec_")
        .unwrap_or(&config.secret);
    let Ok(secret_bytes) = BASE64.decode(trimmed_secret) else {
        return false;
    };
    let prefix = format!("{id}.{time}.");
    let expected = hmac_sha256(&secret_bytes, prefix.as_bytes(), raw);
    given.split(' ').any(|token| {
        token
            .strip_prefix("v1,")
            .and_then(|b64| BASE64.decode(b64).ok())
            .is_some_and(|decoded| constant_time_eq(&expected, &decoded))
    })
}

/// `t=<ts>,v1=<hex>` in `header`, an HMAC-SHA256 of `<ts>.<body>` (Stripe and `@blok/webhooks`).
fn verify_timestamped(
    header: &str,
    config: &SignatureConfig,
    raw: &[u8],
    headers: &BTreeMap<String, HeaderValue>,
    now_ms: u64,
) -> bool {
    let Some(raw_header) = header_first(headers, header) else {
        return false;
    };
    let parts: Vec<(&str, &str)> = raw_header
        .split(',')
        .filter_map(|part| part.trim().split_once('='))
        .collect();
    let Some(time) = parts.iter().find(|(k, _)| *k == "t").map(|(_, v)| *v) else {
        return false;
    };
    if !is_recent(time, now_ms) {
        return false;
    }
    let prefix = format!("{time}.");
    let expected = hmac_sha256(config.secret.as_bytes(), prefix.as_bytes(), raw);
    parts.iter().any(|(k, v)| {
        *k == "v1" && decode_hex(v).is_some_and(|decoded| constant_time_eq(&expected, &decoded))
    })
}

fn verify_simple(
    header_name: &str,
    prefix: &str,
    encoding: SignatureEncoding,
    secret: &str,
    raw: &[u8],
    headers: &BTreeMap<String, HeaderValue>,
) -> bool {
    let Some(given) = header_first(headers, header_name) else {
        return false;
    };
    let Some(encoded) = given.strip_prefix(prefix) else {
        return false;
    };
    let decoded = match encoding {
        SignatureEncoding::Hex => decode_hex(encoded),
        SignatureEncoding::Base64 => BASE64.decode(encoded).ok(),
    };
    let Some(decoded) = decoded else {
        return false;
    };
    let expected = hmac_sha256(secret.as_bytes(), b"", raw);
    constant_time_eq(&expected, &decoded)
}

pub(crate) fn header_first<'a>(
    headers: &'a BTreeMap<String, HeaderValue>,
    name: &str,
) -> Option<&'a str> {
    let lower = name.to_ascii_lowercase();
    headers.iter().find_map(|(k, v)| {
        if k.to_ascii_lowercase() == lower {
            v.first()
        } else {
            None
        }
    })
}

#[allow(clippy::cast_precision_loss)]
fn is_recent(seconds: &str, now_ms: u64) -> bool {
    if seconds.is_empty() || !seconds.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Ok(ts) = seconds.parse::<f64>() else {
        return false;
    };
    let now_secs = (now_ms as f64) / 1000.0;
    (now_secs - ts).abs() <= TOLERANCE_SECONDS
}

/// Standard RFC 2104 HMAC-SHA256 over `prefix || body`.
pub(crate) fn hmac_sha256(key: &[u8], prefix: &[u8], body: &[u8]) -> [u8; 32] {
    let mut k_pad = [0u8; SHA256_BLOCK_LEN];
    if key.len() > SHA256_BLOCK_LEN {
        let hashed = Sha256::digest(key);
        k_pad[..32].copy_from_slice(&hashed);
    } else {
        k_pad[..key.len()].copy_from_slice(key);
    }

    let mut inner_pad = [0x36u8; SHA256_BLOCK_LEN];
    let mut outer_pad = [0x5cu8; SHA256_BLOCK_LEN];
    for i in 0..SHA256_BLOCK_LEN {
        inner_pad[i] ^= k_pad[i];
        outer_pad[i] ^= k_pad[i];
    }

    let mut inner = Sha256::new();
    inner.update(inner_pad);
    inner.update(prefix);
    inner.update(body);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(outer_pad);
    outer.update(inner_digest);
    outer.finalize().into()
}

/// Computes a lowercase hex RFC 2104 HMAC-SHA256 digest for webhook signing and tests.
pub fn sign_hmac_hex(secret: &[u8], body: &[u8]) -> String {
    use std::fmt::Write as _;
    let digest = hmac_sha256(secret, &[], body);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blok_config(secret: &str) -> SignatureConfig {
        SignatureConfig {
            scheme: SignatureScheme::Blok,
            secret: secret.to_owned(),
            header: None,
            encoding: None,
            prefix: None,
        }
    }

    /// What `@blok/webhooks` sends (BLOK-201): `t=<ts>,v1=<hex HMAC(<ts>.<body>)>`.
    fn blok_headers(secret: &str, ts: u64, body: &[u8]) -> BTreeMap<String, HeaderValue> {
        let signed = [format!("{ts}.").as_bytes(), body].concat();
        let hex = sign_hmac_hex(secret.as_bytes(), &signed);
        BTreeMap::from([(
            "X-Blok-Signature".to_owned(),
            HeaderValue::Single(format!("t={ts},v1={hex}")),
        )])
    }

    #[test]
    fn a_blok_app_verifies_another_blok_apps_delivery() {
        let body = br#"{"id":"whd_1","event":"order.paid","data":{}}"#;
        let now_ms = 1_800_000_000_000;
        let headers = blok_headers("pw", 1_800_000_000, body);
        assert!(verify_signature(&blok_config("pw"), body, &headers, now_ms));
        assert!(!verify_signature(
            &blok_config("other"),
            body,
            &headers,
            now_ms
        ));
        assert!(!verify_signature(
            &blok_config("pw"),
            b"{}",
            &headers,
            now_ms
        ));
        let late = now_ms + 10 * 60 * 1000;
        assert!(!verify_signature(&blok_config("pw"), body, &headers, late));
        let stripe = SignatureConfig {
            scheme: SignatureScheme::Stripe,
            ..blok_config("pw")
        };
        assert!(
            !verify_signature(&stripe, body, &headers, now_ms),
            "header differs"
        );
    }
}
