//! `data/merge@1`: merges a list of objects into one, later ones winning. Shallow by default
//! (a key of a later object replaces the whole value); `deep: true` merges nested objects key
//! by key (lists and other values are still replaced, never concatenated).

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Map, Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node};
use crate::stdlib_data::list;

pub const ID: &str = "data/merge@1";

/// Input `{objects, deep?}`; output `{value}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Merges objects into one, later ones winning (shallow, or deep for nested objects).",
            "input": { "type": "object", "additionalProperties": false, "required": ["objects"],
                "properties": {
                    "objects": { "type": "array", "items": { "type": "object" },
                        "description": "The objects, in order (up to 10000)." },
                    "deep": { "type": "boolean", "default": false,
                        "description": "Merge nested objects key by key instead of replacing them." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["value"],
                "properties": { "value": { "type": "object" } } },
            "errors": ["too_large"],
            "errorMeanings": { "too_large": "There are more than 10000 objects." }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let deep = input.get("deep").and_then(Value::as_bool).unwrap_or(false);
    let mut out = Map::new();
    for object in list(input, "objects", call)?
        .iter()
        .filter_map(Value::as_object)
    {
        if deep {
            merge_deep(&mut out, object);
        } else {
            out.extend(object.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
    }
    Ok(json!({ "value": out }))
}

fn merge_deep(into: &mut Map<String, Value>, from: &Map<String, Value>) {
    for (key, value) in from {
        match (into.get_mut(key), value) {
            (Some(Value::Object(inner)), Value::Object(more)) => merge_deep(inner, more),
            _ => {
                into.insert(key.clone(), value.clone());
            }
        }
    }
}
