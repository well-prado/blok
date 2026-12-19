//! `crypto/random@1`: a secret random token (an API key, a refresh token, a reset link's code,
//! an e-mail confirmation), `bytes` long before encoding, with an optional `prefix` (`rt_`).

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, encode, int, node, opt_text, text};

pub const ID: &str = "crypto/random@1";

/// Input `{bytes?, encoding?, prefix?}`; output `{value}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Makes a secret random token (API key, reset code): `bytes` random bytes in base64url or hex.",
            "input": { "type": "object", "additionalProperties": false, "properties": {
                "bytes": { "type": "integer", "minimum": 8, "maximum": 1024, "default": 32 },
                "encoding": { "type": "string", "enum": ["hex", "base64", "base64url"], "default": "base64url" },
                "prefix": { "type": "string", "default": "" }
            } },
            "output": { "type": "object", "additionalProperties": false, "required": ["value"],
                "properties": { "value": { "type": "string" } } },
            "errors": ["random_unavailable"],
            "errorMeanings": { "random_unavailable": "The system's random source failed; nothing was made." }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let len = usize::try_from(int(input, "bytes", 32).clamp(8, 1024)).unwrap_or(32);
    let mut bytes = vec![0_u8; len];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| call.fail("random_unavailable", "The random source failed."))?;
    let encoding = opt_text(input, "encoding").unwrap_or("base64url");
    let value = encode(&bytes, encoding).unwrap_or_default();
    Ok(json!({ "value": format!("{}{value}", text(input, "prefix")) }))
}
