//! `data/dedupe@1`: a list without its repeated items, keeping the first of each. Two items
//! repeat when the fields named by `by` (paths; a missing field reads as null) are equal, or,
//! without `by`, when the whole items are (numbers by value, objects whatever their key order).

use std::collections::HashSet;
use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node};
use crate::stdlib_data::{canonical, get, list, paths, paths_schema};

pub const ID: &str = "data/dedupe@1";

/// Input `{items, by?}`; output `{items, removed}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Removes repeated items from a list, by a key field (or fields) or the whole item, keeping the first.",
            "input": { "type": "object", "additionalProperties": false, "required": ["items"],
                "properties": {
                    "items": { "type": "array", "description": "Up to 10000 items." },
                    "by": paths_schema("The key field path (or paths); the whole item when absent.")
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["items", "removed"],
                "properties": {
                    "items": { "type": "array" },
                    "removed": { "type": "integer", "description": "How many repeated items were dropped." }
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
    let by = paths(input.get("by"));
    let mut seen = HashSet::new();
    let kept: Vec<&Value> = items
        .iter()
        .filter(|item| {
            let key = if by.is_empty() {
                canonical(item)
            } else {
                let parts: Vec<Value> = by
                    .iter()
                    .map(|p| get(item, p).cloned().unwrap_or(Value::Null))
                    .collect();
                canonical(&Value::Array(parts))
            };
            seen.insert(key)
        })
        .collect();
    Ok(json!({ "removed": items.len() - kept.len(), "items": kept }))
}
