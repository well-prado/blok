//! `data/omit@1`: removes the named fields from an object, or from each object of a list. A
//! field is a path (`customer.document`); a path that is missing changes nothing. Paths walk
//! objects only.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node};
use crate::stdlib_data::{any_paths_schema, each_object, paths, remove_field};

pub const ID: &str = "data/omit@1";

/// Input `{value, fields}`; output `{value}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Removes the named fields (paths like a.b.c) from an object, or from each object of a list.",
            "input": { "type": "object", "additionalProperties": false, "required": ["value", "fields"],
                "properties": {
                    "value": { "type": ["object", "array"], "description": "An object, or a list of up to 10000 objects." },
                    "fields": any_paths_schema("The field paths to remove.")
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["value"],
                "properties": { "value": { "type": ["object", "array"] } } },
            "errors": ["too_large", "invalid_input"],
            "errorMeanings": {
                "too_large": "The list has more than 10000 items.",
                "invalid_input": "An item of the list is not an object."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let fields = paths(input.get("fields"));
    let value = each_object(input, call, |object| {
        let mut out = object.clone();
        for path in &fields {
            remove_field(&mut out, path);
        }
        out
    })?;
    Ok(json!({ "value": value }))
}
