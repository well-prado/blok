//! `webhook/sign@1`: signs an outgoing webhook as Standard Webhooks (standardwebhooks.com) does:
//! HMAC-SHA256 of `<id>.<timestamp>.<payload>` under the `key` connection's `secret`
//! (`whsec_<base64>`, its decoded bytes; a secret without the prefix is used as its text),
//! answered as the `webhook-id`, `webhook-timestamp` and `webhook-signature: v1,<base64>` headers
//! to hand to `http/request@1`. Give the same `id` on a retry of the same message.
//!
//! Standard Webhooks gives every endpoint its own secret (BLOK-152): `secret` signs with the one
//! the app stored for the endpoint, and `derive: <endpoint id>` with one derived from the
//! connection's key, HMAC-SHA256(key, `webhook-endpoint:<endpoint id>`), answered as `secret`
//! (`whsec_<base64>`) for the app to give that receiver once. Neither signs with the key itself.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use ring::hmac;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, opt_text, text};
use crate::stdlib_tokens::{b64, b64_decode, b64url, now_s, random, secret};

pub const ID: &str = "webhook/sign@1";

/// Input `{payload, id?, timestamp?, secret? | derive?}` and connection `key`; output `{id,
/// timestamp, signature, headers, secret?}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Signs an outgoing webhook in the Standard Webhooks format (webhook-id, webhook-timestamp, webhook-signature headers).",
            "input": { "type": "object", "additionalProperties": false, "required": ["payload"],
                "properties": {
                    "payload": { "type": "string", "description": "The exact body sent." },
                    "id": { "type": "string", "minLength": 1, "description": "The message id; msg_<random> when unset. Keep it on retries." },
                    "timestamp": { "type": "integer", "minimum": 0, "description": "Unix seconds; now when unset." },
                    "secret": { "type": "string", "minLength": 1, "description": "This endpoint's own secret (whsec_<base64>, or text), stored by the app; signs instead of the key connection, which may then be unbound." },
                    "derive": { "type": "string", "minLength": 1, "description": "An endpoint id: signs with HMAC-SHA256(key, \"webhook-endpoint:<id>\") and answers it as `secret` (whsec_<base64>) to give that receiver." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["id", "timestamp", "signature", "headers"],
                "properties": {
                    "id": { "type": "string" },
                    "timestamp": { "type": "integer" },
                    "signature": { "type": "string", "description": "v1,<base64>" },
                    "secret": { "type": "string", "description": "With `derive`: the endpoint's whsec_ secret, for its receiver." },
                    "headers": { "type": "object", "additionalProperties": false,
                        "required": ["webhook-id", "webhook-timestamp", "webhook-signature"],
                        "properties": {
                            "webhook-id": { "type": "string" },
                            "webhook-timestamp": { "type": "string" },
                            "webhook-signature": { "type": "string" }
                        } }
                } },
            "connections": { "key": { "provider": "secret", "optional": true } },
            "errors": ["key_missing", "key_invalid", "invalid_input", "random_unavailable"],
            "errorMeanings": {
                "key_missing": "No `secret` input and the step's `key` connection has no `secret` field.",
                "key_invalid": "The secret starts with whsec_ but the rest is not base64.",
                "invalid_input": "Both `secret` and `derive` were given: an endpoint has one secret.",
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
    let (key, endpoint_secret) = signing_key(input, call)?;
    let id = match opt_text(input, "id") {
        Some(id) => id.to_owned(),
        None => format!("msg_{}", b64url(&random(16, call)?)),
    };
    let timestamp = input
        .get("timestamp")
        .and_then(Value::as_i64)
        .unwrap_or_else(|| now_s(input, call));
    let signature = format!("v1,{}", sign(&key, &id, timestamp, text(input, "payload")));
    let mut out = json!({
        "id": id, "timestamp": timestamp, "signature": signature,
        "headers": { "webhook-id": id, "webhook-timestamp": timestamp.to_string(), "webhook-signature": signature }
    });
    if let (Some(secret), Some(map)) = (endpoint_secret, out.as_object_mut()) {
        map.insert("secret".into(), Value::String(secret));
    }
    Ok(out)
}

/// The key this message is signed with, and the `whsec_` secret to answer when it was derived.
fn signing_key(input: &Value, call: &Call<'_>) -> Result<(Vec<u8>, Option<String>), BlokError> {
    match (opt_text(input, "secret"), opt_text(input, "derive")) {
        (Some(_), Some(_)) => Err(call.fail(
            "invalid_input",
            "Give `secret` or `derive`, not both: an endpoint has one secret.",
        )),
        (Some(own), None) => Ok((key_bytes(own, call)?, None)),
        (None, Some(endpoint)) => {
            let master = key_bytes(secret(call)?, call)?;
            let derived = derive_key(&master, endpoint);
            let shown = format!("whsec_{}", b64(&derived));
            Ok((derived, Some(shown)))
        }
        (None, None) => Ok((key_bytes(secret(call)?, call)?, None)),
    }
}

/// An endpoint's own key: HMAC-SHA256(master, `webhook-endpoint:<endpoint>`).
fn derive_key(master: &[u8], endpoint: &str) -> Vec<u8> {
    let key = hmac::Key::new(hmac::HMAC_SHA256, master);
    let label = format!("webhook-endpoint:{endpoint}");
    hmac::sign(&key, label.as_bytes()).as_ref().to_vec()
}

/// The base64 Standard Webhooks signature of a message.
pub(crate) fn sign(key: &[u8], id: &str, timestamp: i64, payload: &str) -> String {
    let content = format!("{id}.{timestamp}.{payload}");
    b64(hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), content.as_bytes()).as_ref())
}

/// A Standard Webhooks secret's key: the base64 after `whsec_`, or the text itself.
pub(crate) fn key_bytes(secret: &str, call: &Call<'_>) -> Result<Vec<u8>, BlokError> {
    match secret.trim().strip_prefix("whsec_") {
        Some(coded) => b64_decode(coded)
            .ok_or_else(|| call.fail("key_invalid", "The text after whsec_ is not base64.")),
        None => Ok(secret.as_bytes().to_vec()),
    }
}
