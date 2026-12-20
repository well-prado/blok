//! `json/parse@1`: a JSON text as its value (any JSON: object, list, text, number, boolean or
//! null); `invalid_json` with the line and column when the text is not JSON.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, text};

pub const ID: &str = "json/parse@1";

/// Input `{text}`; output `{value}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Parses a JSON text into its value.",
            "input": { "type": "object", "additionalProperties": false, "required": ["text"],
                "properties": { "text": { "type": "string" } } },
            "output": { "type": "object", "additionalProperties": false, "required": ["value"],
                "properties": { "value": { "description": "Any JSON value." } } },
            "errors": ["invalid_json"],
            "errorMeanings": { "invalid_json": "The text is not valid JSON." }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let value: Value = serde_json::from_str(text(input, "text")).map_err(|e| {
        let why = format!("Not JSON at line {}, column {}: {e}", e.line(), e.column());
        call.fail("invalid_json", why)
    })?;
    Ok(json!({ "value": value }))
}
