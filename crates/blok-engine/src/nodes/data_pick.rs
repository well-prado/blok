//! `data/pick@1`: keeps only the named fields of an object, or of each object of a list. A
//! field is a path (`customer.address.city`) and keeps its place (`{customer: {address:
//! {city}}}`); a path that is missing is left out. Paths walk objects only.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Map, Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node};
use crate::stdlib_data::{any_paths_schema, each_object, get_in, paths, set_field};

pub const ID: &str = "data/pick@1";

/// Input `{value, fields}`; output `{value}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Keeps only the named fields (paths like a.b.c) of an object, or of each object of a list.",
            "input": { "type": "object", "additionalProperties": false, "required": ["value", "fields"],
                "properties": {
                    "value": { "type": ["object", "array"], "description": "An object, or a list of up to 10000 objects." },
                    "fields": any_paths_schema("The field paths to keep.")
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
        let mut out = Map::new();
        for path in &fields {
            if let Some(found) = get_in(object, path) {
                set_field(&mut out, path, found.clone());
            }
        }
        out
    })?;
    Ok(json!({ "value": value }))
}
