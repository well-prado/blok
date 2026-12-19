//! `id/uuid@1`: a new UUID, version 4 (random) or 7 (time-ordered, so rows keyed by it insert
//! in order and sort by creation), with an optional `prefix` (`ord_`) and the dashes kept or
//! dropped. A durable run journals it like any output, so a replay reuses the same id.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, encode, int, node, text};

pub const ID: &str = "id/uuid@1";

/// Input `{version?: 4 | 7, prefix?, dashes?}`; output `{id}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Makes a new unique id (UUID v4, or v7 ordered by time), with an optional prefix.",
            "input": { "type": "object", "additionalProperties": false, "properties": {
                "version": { "type": "integer", "enum": [4, 7], "default": 4 },
                "prefix": { "type": "string", "default": "" },
                "dashes": { "type": "boolean", "default": true }
            } },
            "output": { "type": "object", "additionalProperties": false, "required": ["id"],
                "properties": { "id": { "type": "string" } } },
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
    let mut bytes = [0_u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| call.fail("random_unavailable", "The random source failed."))?;
    let id = uuid(bytes, int(input, "version", 4) == 7, call.now_ms);
    let dashes = input.get("dashes").and_then(Value::as_bool).unwrap_or(true);
    let id = if dashes { id } else { id.replace('-', "") };
    Ok(json!({ "id": format!("{}{id}", text(input, "prefix")) }))
}

/// RFC 9562: v7 puts the Unix time in milliseconds in its first 48 bits.
fn uuid(mut bytes: [u8; 16], v7: bool, now_ms: u64) -> String {
    if v7 {
        bytes[..6].copy_from_slice(&now_ms.to_be_bytes()[2..]);
    }
    bytes[6] = (bytes[6] & 0x0f) | if v7 { 0x70 } else { 0x40 };
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = encode(&bytes, "hex").unwrap_or_default();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

#[cfg(test)]
mod tests {
    use super::uuid;

    #[test]
    fn version_and_variant_bits_are_set() {
        let v4 = uuid([0xff; 16], false, 0);
        assert_eq!(v4, "ffffffff-ffff-4fff-bfff-ffffffffffff");
        let v7 = uuid([0; 16], true, 0x0191_2345_6789);
        assert_eq!(v7, "01912345-6789-7000-8000-000000000000");
    }
}
