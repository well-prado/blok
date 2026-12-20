//! `data/chunk@1`: a list split into batches of `size` items (the last one may be shorter), for
//! a step with `each` over the batches or an API that takes a few items per call.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, int, node};
use crate::stdlib_data::list;

pub const ID: &str = "data/chunk@1";

/// Input `{items, size}`; output `{chunks, count}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Splits a list into batches of size items (the last one may be shorter).",
            "input": { "type": "object", "additionalProperties": false, "required": ["items", "size"],
                "properties": {
                    "items": { "type": "array", "description": "Up to 10000 items." },
                    "size": { "type": "integer", "minimum": 1, "maximum": 10000 }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["chunks", "count"],
                "properties": {
                    "chunks": { "type": "array", "items": { "type": "array" } },
                    "count": { "type": "integer", "description": "How many batches." }
                } },
            "errors": ["too_large"],
            "errorMeanings": { "too_large": "The list has more than 10000 items." }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let items = list(input, "items", call)?;
    let size = usize::try_from(int(input, "size", 1)).unwrap_or(1).max(1);
    let chunks: Vec<&[Value]> = items.chunks(size).collect();
    Ok(json!({ "count": chunks.len(), "chunks": chunks }))
}
