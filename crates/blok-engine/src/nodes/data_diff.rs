//! `data/diff@1`: what changed from one object to another, for an audit trail: the fields
//! `added` (only in `after`), `removed` (only in `before`) and `changed` (`from` and `to`),
//! each named by its path (`address.city`). Nested objects are compared field by field unless
//! `deep` is false; lists and other values are compared whole (numbers by value). Entries come
//! sorted by path.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Map, Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node};
use crate::stdlib_data::same;

pub const ID: &str = "data/diff@1";

/// Input `{before, after, deep?}`; output `{added, removed, changed, equal}`.
pub fn contract() -> NodeContract {
    let entry = |props: Value| {
        json!({ "type": "array", "items": { "type": "object", "additionalProperties": false,
            "required": props.as_object().map(|m| m.keys().cloned().collect::<Vec<_>>()).unwrap_or_default(),
            "properties": props } })
    };
    parse(
        ID,
        json!({
            "description": "Lists the fields added, removed and changed from one object to another (for audit).",
            "input": { "type": "object", "additionalProperties": false, "required": ["before", "after"],
                "properties": {
                    "before": { "type": "object" },
                    "after": { "type": "object" },
                    "deep": { "type": "boolean", "default": true,
                        "description": "Compare nested objects field by field." }
                } },
            "output": { "type": "object", "additionalProperties": false,
                "required": ["added", "removed", "changed", "equal"],
                "properties": {
                    "added": entry(json!({ "path": { "type": "string" }, "value": {} })),
                    "removed": entry(json!({ "path": { "type": "string" }, "value": {} })),
                    "changed": entry(json!({ "path": { "type": "string" }, "from": {}, "to": {} })),
                    "equal": { "type": "boolean" }
                } }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

#[derive(Default)]
struct Changes {
    added: Vec<Value>,
    removed: Vec<Value>,
    changed: Vec<Value>,
}

#[allow(clippy::unnecessary_wraps)] // a standard node's function has this signature (stdlib::Run)
fn run(input: &Value, _call: &Call<'_>) -> Result<Value, BlokError> {
    let empty = Map::new();
    let object = |key: &str| input.get(key).and_then(Value::as_object).unwrap_or(&empty);
    let deep = input.get("deep").and_then(Value::as_bool).unwrap_or(true);
    let mut changes = Changes::default();
    diff(object("before"), object("after"), "", deep, &mut changes);
    let equal =
        changes.added.is_empty() && changes.removed.is_empty() && changes.changed.is_empty();
    Ok(json!({
        "added": changes.added, "removed": changes.removed, "changed": changes.changed, "equal": equal
    }))
}

fn diff(
    before: &Map<String, Value>,
    after: &Map<String, Value>,
    prefix: &str,
    deep: bool,
    out: &mut Changes,
) {
    let mut keys: Vec<&String> = before.keys().chain(after.keys()).collect();
    keys.sort();
    keys.dedup();
    for key in keys {
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        match (before.get(key), after.get(key)) {
            (Some(old), None) => out.removed.push(json!({ "path": path, "value": old })),
            (None, Some(new)) => out.added.push(json!({ "path": path, "value": new })),
            (Some(Value::Object(old)), Some(Value::Object(new))) if deep => {
                diff(old, new, &path, deep, out);
            }
            (Some(old), Some(new)) if !same(old, new) => {
                out.changed
                    .push(json!({ "path": path, "from": old, "to": new }));
            }
            _ => {}
        }
    }
}
