//! `webhook/endpoint-secret@1`: the secret one webhook endpoint verifies with, derived from the
//! `key` connection's `secret` for the endpoint's id: `whsec_<base64>` of the key that
//! `webhook/sign@1` signs with when given the same `derive`. Show it to the endpoint's owner once,
//! when they subscribe; a leaked endpoint secret signs for no other endpoint, and nothing is stored.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use super::webhook_sign::{derive, derive_schema, key_bytes};
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, text};
use crate::stdlib_tokens::{b64, secret};

pub const ID: &str = "webhook/endpoint-secret@1";

/// Input `{derive}` and connection `key`; output `{secret}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "The whsec_ secret of one webhook endpoint, derived from the key connection's secret; webhook/sign@1 with the same derive signs for it.",
            "input": { "type": "object", "additionalProperties": false, "required": ["derive"],
                "properties": { "derive": derive_schema() } },
            "output": { "type": "object", "additionalProperties": false, "required": ["secret"],
                "properties": {
                    "secret": { "type": "string", "description": "whsec_<base64>: hand it to the endpoint's owner." }
                } },
            "connections": { "key": { "provider": "secret" } },
            "errors": ["key_missing", "key_invalid"],
            "errorMeanings": {
                "key_missing": "The step's `key` connection has no `secret` field.",
                "key_invalid": "The secret starts with whsec_ but the rest is not base64."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let master = key_bytes(secret(call)?, call)?;
    let key = derive(&master, text(input, "derive"));
    Ok(json!({ "secret": format!("whsec_{}", b64(&key)) }))
}
