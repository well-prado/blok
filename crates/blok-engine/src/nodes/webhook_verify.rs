//! `webhook/verify@1`: whether an incoming webhook is authentic and fresh, under the `key`
//! connection's `secret` or one of its `previous` secrets (separated by spaces or commas).
//!
//! - `scheme: "standard"` (default): Standard Webhooks (also Svix): `webhook-id`,
//!   `webhook-timestamp` and `webhook-signature` (`v1,<base64>`, several separated by spaces)
//!   read from `headers` (`${request.headers}`, `svix-*` names too) or given as `id`, `timestamp`
//!   and `signature`; the secret is `whsec_<base64>` as in `webhook/sign@1`.
//! - `scheme: "hmac"`: a PSP's own HMAC (`algorithm`, `encoding`, `prefix` as
//!   `crypto/hmac-verify@1`) of `payload`, or of `<timestamp>.<payload>` when a `timestamp` is
//!   given (Stripe-style), the secret used as its text.
//!
//! With `derive` (an endpoint's id), each secret is first turned into that endpoint's own key,
//! as `webhook/sign@1` does.
//!
//! A `timestamp` further than `tolerance` seconds from now is refused either way. Answers
//! `{valid, reason, id, timestamp}`, reasons `malformed`, `expired`, `not_yet_valid` and
//! `invalid_signature`; signatures are compared in constant time.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use ring::hmac;
use serde_json::{Value, json};

use super::SystemDeps;
use super::webhook_sign::{derive_schema, endpoint_key, key_bytes, sign};
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, decode, encodings, int, node, opt_text, text};
use crate::stdlib_tokens::{b64_decode, now_s, now_schema, secrets};

pub const ID: &str = "webhook/verify@1";

/// Input `{payload, scheme?, headers?, id?, timestamp?, signature?, tolerance?, algorithm?,
/// encoding?, prefix?, now?, derive?}` and connection `key`; output `{valid, reason, id, timestamp}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Checks an incoming webhook's signature and age: Standard Webhooks (webhook-* headers) or a PSP's plain HMAC.",
            "input": { "type": "object", "additionalProperties": false, "required": ["payload"],
                "properties": {
                    "payload": { "type": "string", "description": "The raw body, exactly as received." },
                    "scheme": { "type": "string", "enum": ["standard", "hmac"], "default": "standard" },
                    "headers": { "type": "object", "description": "The request's headers (${request.headers}), for the standard scheme." },
                    "id": { "type": "string" },
                    "timestamp": { "type": ["integer", "string"], "description": "Unix seconds." },
                    "signature": { "type": "string" },
                    "tolerance": { "type": "integer", "minimum": 1, "maximum": 86400, "default": 300, "description": "Seconds a timestamp may be from now." },
                    "algorithm": { "type": "string", "enum": ["sha256", "sha512"], "default": "sha256" },
                    "encoding": encodings(),
                    "prefix": { "type": "string", "default": "", "description": "hmac scheme: taken off the signature first, like \"sha256=\"." },
                    "now": now_schema(),
                    "derive": derive_schema()
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["valid", "reason", "id", "timestamp"],
                "properties": {
                    "valid": { "type": "boolean" },
                    "reason": { "type": ["string", "null"], "description": "malformed, expired, not_yet_valid or invalid_signature; null when valid." },
                    "id": { "type": ["string", "null"] },
                    "timestamp": { "type": ["integer", "null"] }
                } },
            "connections": { "key": { "provider": "secret" } },
            "errors": ["key_missing", "key_invalid"],
            "errorMeanings": {
                "key_missing": "The step's `key` connection has no `secret` field.",
                "key_invalid": "A standard-scheme secret starts with whsec_ but the rest is not base64."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

/// What the message says about itself.
struct Message {
    id: Option<String>,
    timestamp: Option<i64>,
    signature: Option<String>,
    /// A timestamp was given but is not a number.
    bad_timestamp: bool,
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let keys = secrets(call)?;
    let standard = opt_text(input, "scheme") != Some("hmac");
    let msg = message(input, standard);
    let answer = |reason: Option<&str>| json!({ "valid": reason.is_none(), "reason": reason, "id": msg.id, "timestamp": msg.timestamp });
    let Some(signature) = msg.signature.as_deref().filter(|_| !msg.bad_timestamp) else {
        return Ok(answer(Some("malformed")));
    };
    if let Some(at) = msg.timestamp {
        let tolerance = int(input, "tolerance", 300);
        let now = now_s(input, call);
        if at < now.saturating_sub(tolerance) {
            return Ok(answer(Some("expired")));
        }
        if at > now.saturating_add(tolerance) {
            return Ok(answer(Some("not_yet_valid")));
        }
    }
    let payload = text(input, "payload");
    let valid = if standard {
        let (Some(id), Some(at)) = (msg.id.as_deref(), msg.timestamp) else {
            return Ok(answer(Some("malformed")));
        };
        let mut valid = false;
        for key in keys {
            let expected = sign(&endpoint_key(key_bytes(key, call)?, input), id, at, payload);
            valid |= standard_match(&expected, signature);
        }
        valid
    } else {
        hmac_match(input, &keys, &msg, signature)
    };
    Ok(answer((!valid).then_some("invalid_signature")))
}

/// The id, timestamp and signature, from the inputs or (standard scheme) the headers.
fn message(input: &Value, standard: bool) -> Message {
    let header = |part: &str| -> Option<String> {
        let headers = input.get("headers").and_then(Value::as_object)?;
        headers.iter().find_map(|(name, value)| {
            let name = name.to_ascii_lowercase();
            let hit =
                standard && (name == format!("webhook-{part}") || name == format!("svix-{part}"));
            hit.then(|| value.as_str().map(str::to_owned)).flatten()
        })
    };
    let own = |key: &str| opt_text(input, key).map(str::to_owned);
    let timestamp = match input.get("timestamp") {
        Some(Value::Number(n)) => n.as_i64().map(|n| n.to_string()),
        Some(Value::String(s)) => Some(s.clone()),
        _ => header("timestamp"),
    };
    let parsed = timestamp.as_deref().and_then(|t| t.trim().parse().ok());
    Message {
        id: own("id").or_else(|| header("id")),
        bad_timestamp: timestamp.is_some() && parsed.is_none(),
        timestamp: parsed,
        signature: own("signature").or_else(|| header("signature")),
    }
}

/// Whether one `v1,<base64>` entry of a signature header is `expected`, in constant time.
fn standard_match(expected: &str, header: &str) -> bool {
    let Some(expected) = b64_decode(expected) else {
        return false;
    };
    let mut found = false;
    for entry in header.split_whitespace() {
        if let Some(given) = entry.strip_prefix("v1,").and_then(b64_decode) {
            found |= bool::from(subtle::ConstantTimeEq::ct_eq(
                expected.as_slice(),
                given.as_slice(),
            ));
        }
    }
    found
}

/// Whether a plain HMAC signature matches under any key.
fn hmac_match(input: &Value, keys: &[&str], msg: &Message, signature: &str) -> bool {
    let signature = signature.trim();
    let signature = signature
        .strip_prefix(text(input, "prefix"))
        .unwrap_or(signature);
    let encoding = opt_text(input, "encoding").unwrap_or("hex");
    let given = if encoding == "hex" {
        decode(&signature.to_ascii_lowercase(), encoding)
    } else {
        decode(signature, encoding)
    };
    let Some(given) = given else {
        return false;
    };
    let content = match msg.timestamp {
        Some(at) => format!("{at}.{}", text(input, "payload")),
        None => text(input, "payload").to_owned(),
    };
    let algorithm = match opt_text(input, "algorithm") {
        Some("sha512") => hmac::HMAC_SHA512,
        _ => hmac::HMAC_SHA256,
    };
    let mut valid = false;
    for key in keys {
        valid |= hmac::verify(
            &hmac::Key::new(algorithm, &endpoint_key(key.as_bytes().to_vec(), input)),
            content.as_bytes(),
            &given,
        )
        .is_ok();
    }
    valid
}
