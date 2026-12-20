//! `data/sort@1`: a list sorted by one field or several (paths like `a.b`), each ascending or
//! descending. Missing and null values go last in either direction; the sort is stable, so
//! items that tie keep their order. Numbers sort by value and texts by their bytes (code
//! points); fields that mix kinds sort booleans, then numbers, texts, lists, objects.

use std::cmp::Ordering;
use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, opt_text};
use crate::stdlib_data::{get, list, total_order};

pub const ID: &str = "data/sort@1";

/// Input `{items, by, order?}`; output `{items}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Sorts a list by one or more fields, ascending or descending, nulls last.",
            "input": { "type": "object", "additionalProperties": false, "required": ["items", "by"],
                "properties": {
                    "items": { "type": "array", "description": "Up to 10000 items." },
                    "by": { "anyOf": [
                        { "type": "string", "minLength": 1 },
                        { "type": "array", "minItems": 1, "items": { "anyOf": [
                            { "type": "string", "minLength": 1 },
                            { "type": "object", "additionalProperties": false, "required": ["field"],
                              "properties": {
                                  "field": { "type": "string", "minLength": 1 },
                                  "order": { "type": "string", "enum": ["asc", "desc"] }
                              } }
                        ] } }
                    ], "description": "A field path, or a list of paths or {field, order}, first one first." },
                    "order": { "type": "string", "enum": ["asc", "desc"], "default": "asc",
                        "description": "The order of the fields given without one." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["items"],
                "properties": { "items": { "type": "array" } } },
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
    let mut items = list(input, "items", call)?.to_vec();
    let desc = opt_text(input, "order") == Some("desc");
    let keys: Vec<(String, bool)> = match input.get("by") {
        Some(Value::String(field)) => vec![(field.clone(), desc)],
        Some(Value::Array(all)) => all
            .iter()
            .filter_map(|k| match k {
                Value::String(field) => Some((field.clone(), desc)),
                Value::Object(_) => Some((
                    opt_text(k, "field")?.to_owned(),
                    opt_text(k, "order").map_or(desc, |o| o == "desc"),
                )),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    items.sort_by(|a, b| {
        keys.iter()
            .map(|(field, desc)| by_field(a, b, field, *desc))
            .find(|o| o.is_ne())
            .unwrap_or(Ordering::Equal)
    });
    Ok(json!({ "items": items }))
}

fn by_field(a: &Value, b: &Value, field: &str, desc: bool) -> Ordering {
    let present = |v: &Value| get(v, field).filter(|x| !x.is_null()).cloned();
    match (present(a), present(b)) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) if desc => total_order(&y, &x),
        (Some(x), Some(y)) => total_order(&x, &y),
    }
}
