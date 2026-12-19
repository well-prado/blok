//! `data/cursor@1`: the key a `data/page@1` cursor holds, for the next page's query
//! (`WHERE id > :after`). No cursor (the first page) gives `after: null`; a cursor that was not
//! made by `data/page@1` fails with `invalid_cursor`, a 400 for whoever sent it.

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, opt_text};

pub const ID: &str = "data/cursor@1";

/// Input `{cursor?}`; output `{after}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Reads the key out of a data/page@1 cursor for the next page's query (null on the first page).",
            "input": { "type": "object", "additionalProperties": false,
                "properties": { "cursor": { "type": ["string", "null"] } } },
            "output": { "type": "object", "additionalProperties": false, "required": ["after"],
                "properties": { "after": { "description": "The last key of the previous page, or null." } } },
            "errors": ["invalid_cursor"],
            "errorMeanings": { "invalid_cursor": "The cursor was not made by data/page@1." }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let Some(text) = opt_text(input, "cursor").filter(|c| !c.is_empty()) else {
        return Ok(json!({ "after": null }));
    };
    let after = URL_SAFE_NO_PAD
        .decode(text.trim_end_matches('='))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .ok_or_else(|| call.fail("invalid_cursor", "The cursor is not one this API made."))?;
    Ok(json!({ "after": after }))
}
