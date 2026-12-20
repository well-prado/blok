//! `data/flatten@1`: a nested object as one level of `a.b.c` keys (`mode: "flatten"`, the
//! default), or such keys back into nested objects (`mode: "unflatten"`). Lists and empty
//! objects stay whole values. `separator` (default `.`) joins and splits the keys; unflatten
//! fails with `key_conflict` when a key is both a value and a parent (`a` and `a.b`).

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Map, Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, opt_text};
use crate::stdlib_data::limit;

pub const ID: &str = "data/flatten@1";

/// Input `{value, mode?, separator?}`; output `{value}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Turns a nested object into a.b.c keys, or (unflatten) a.b.c keys back into nested objects.",
            "input": { "type": "object", "additionalProperties": false, "required": ["value"],
                "properties": {
                    "value": { "type": "object" },
                    "mode": { "type": "string", "enum": ["flatten", "unflatten"], "default": "flatten" },
                    "separator": { "type": "string", "minLength": 1, "default": "." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["value"],
                "properties": { "value": { "type": "object" } } },
            "errors": ["too_large", "key_conflict"],
            "errorMeanings": {
                "too_large": "The object has more than 10000 keys (flattened).",
                "key_conflict": "Unflatten: a key is both a value and the parent of another key."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let empty = Map::new();
    let value = input
        .get("value")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let sep = opt_text(input, "separator")
        .filter(|s| !s.is_empty())
        .unwrap_or(".");
    let mut out = Map::new();
    if opt_text(input, "mode") == Some("unflatten") {
        limit(value.len(), "value", call)?;
        for (key, item) in value {
            put(
                &mut out,
                key.split(sep).collect::<Vec<_>>().as_slice(),
                item.clone(),
            )
            .map_err(|()| {
                call.fail(
                    "key_conflict",
                    format!("\"{key}\" conflicts with another key."),
                )
            })?;
        }
    } else {
        flatten(value, "", sep, &mut out);
        limit(out.len(), "value", call)?;
    }
    Ok(json!({ "value": out }))
}

fn flatten(map: &Map<String, Value>, prefix: &str, sep: &str, out: &mut Map<String, Value>) {
    for (key, value) in map {
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}{sep}{key}")
        };
        match value {
            Value::Object(inner) if !inner.is_empty() => flatten(inner, &path, sep, out),
            _ => {
                out.insert(path, value.clone());
            }
        }
    }
}

fn put(map: &mut Map<String, Value>, parts: &[&str], value: Value) -> Result<(), ()> {
    match parts {
        [] => Err(()),
        [last] => {
            if map.contains_key(*last) {
                return Err(());
            }
            map.insert((*last).to_owned(), value);
            Ok(())
        }
        [head, rest @ ..] => {
            let next = map
                .entry((*head).to_owned())
                .or_insert_with(|| Value::Object(Map::new()));
            match next {
                Value::Object(inner) => put(inner, rest, value),
                _ => Err(()),
            }
        }
    }
}
