//! `webhook/sign@1`: signs an outgoing webhook as Standard Webhooks (standardwebhooks.com) does:
//! HMAC-SHA256 of `<id>.<timestamp>.<payload>` under the `key` connection's `secret`
//! (`whsec_<base64>`, its decoded bytes; a secret without the prefix is used as its text),
//! answered as the `webhook-id`, `webhook-timestamp` and `webhook-signature: v1,<base64>` headers
//! to hand to `http/request@1`. Give the same `id` on a retry of the same message.
//! With `derive` (an endpoint's id), it signs with that endpoint's own key, derived from the
//! connection's secret, so each subscriber holds a secret of its own (`webhook/endpoint-secret@1`
//! gives it) and one leaked secret signs for no other endpoint.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use ring::hmac;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, opt_text, text};
use crate::stdlib_tokens::{b64, b64_decode, b64url, now_s, random, secret};

pub const ID: &str = "webhook/sign@1";

/// Input `{payload, id?, timestamp?, derive?}` and connection `key`; output `{id, timestamp, signature,
/// headers}`.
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
                    "derive": derive_schema()
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["id", "timestamp", "signature", "headers"],
                "properties": {
                    "id": { "type": "string" },
                    "timestamp": { "type": "integer" },
                    "signature": { "type": "string", "description": "v1,<base64>" },
                    "headers": { "type": "object", "additionalProperties": false,
                        "required": ["webhook-id", "webhook-timestamp", "webhook-signature"],
                        "properties": {
                            "webhook-id": { "type": "string" },
                            "webhook-timestamp": { "type": "string" },
                            "webhook-signature": { "type": "string" }
                        } }
                } },
            "connections": { "key": { "provider": "secret" } },
            "errors": ["key_missing", "key_invalid", "random_unavailable"],
            "errorMeanings": {
                "key_missing": "The step's `key` connection has no `secret` field.",
                "key_invalid": "The secret starts with whsec_ but the rest is not base64.",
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
    let key = endpoint_key(key_bytes(secret(call)?, call)?, input);
    let id = match opt_text(input, "id") {
        Some(id) => id.to_owned(),
        None => format!("msg_{}", b64url(&random(16, call)?)),
    };
    let timestamp = input
        .get("timestamp")
        .and_then(Value::as_i64)
        .unwrap_or_else(|| now_s(input, call));
    let signature = format!("v1,{}", sign(&key, &id, timestamp, text(input, "payload")));
    Ok(json!({
        "id": id, "timestamp": timestamp, "signature": signature,
        "headers": { "webhook-id": id, "webhook-timestamp": timestamp.to_string(), "webhook-signature": signature }
    }))
}

/// The base64 Standard Webhooks signature of a message.
pub(crate) fn sign(key: &[u8], id: &str, timestamp: i64, payload: &str) -> String {
    let content = format!("{id}.{timestamp}.{payload}");
    b64(hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), content.as_bytes()).as_ref())
}

/// The `derive` input: an endpoint's own key.
pub(crate) fn derive_schema() -> Value {
    json!({ "type": "string", "minLength": 1, "maxLength": 200,
        "description": "An endpoint's id: sign with that endpoint's own key, derived from the connection's secret (webhook/endpoint-secret@1 gives the endpoint its secret)." })
}

/// The key that signs for the input's `derive` endpoint, or `master` itself when there is none.
pub(crate) fn endpoint_key(master: Vec<u8>, input: &Value) -> Vec<u8> {
    match opt_text(input, "derive") {
        Some(endpoint) => derive(&master, endpoint),
        None => master,
    }
}

/// An endpoint's own key: HMAC-SHA256 of `blok/webhook/<endpoint>` under the master key.
pub(crate) fn derive(master: &[u8], endpoint: &str) -> Vec<u8> {
    let tag = hmac::sign(
        &hmac::Key::new(hmac::HMAC_SHA256, master),
        format!("blok/webhook/{endpoint}").as_bytes(),
    );
    tag.as_ref().to_vec()
}

/// A Standard Webhooks secret's key: the base64 after `whsec_`, or the text itself.
pub(crate) fn key_bytes(secret: &str, call: &Call<'_>) -> Result<Vec<u8>, BlokError> {
    match secret.trim().strip_prefix("whsec_") {
        Some(coded) => b64_decode(coded)
            .ok_or_else(|| call.fail("key_invalid", "The text after whsec_ is not base64.")),
        None => Ok(secret.as_bytes().to_vec()),
    }
}
