//! What the data nodes in `src/nodes/` share (`data/*`, `json/*`): field paths (`a.b.c`),
//! the list limit, value comparison and the canonical text of a value.
//!
//! A path is a field name or names joined by `.`; a part that is a number picks that item of a
//! list (`lines.0.sku`) when the path is read. Writing a path (`data/pick@1`, `data/omit@1`) only
//! walks objects.

use std::cmp::Ordering;

use blok_domain::BlokError;
use serde_json::{Map, Value};

use crate::stdlib::Call;

/// The most items a data node takes in one list.
pub(crate) const MAX_ITEMS: usize = 10_000;

/// The list at `key` of the input (empty when missing), `too_large` past `MAX_ITEMS`.
pub(crate) fn list<'a>(
    input: &'a Value,
    key: &str,
    call: &Call<'_>,
) -> Result<&'a [Value], BlokError> {
    let items = input
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    limit(items.len(), key, call)?;
    Ok(items)
}

/// `too_large` when `count` passes `MAX_ITEMS`.
pub(crate) fn limit(count: usize, what: &str, call: &Call<'_>) -> Result<(), BlokError> {
    if count > MAX_ITEMS {
        return Err(call.fail(
            "too_large",
            format!("{what} has {count} items; the most is {MAX_ITEMS}."),
        ));
    }
    Ok(())
}

/// The value at `path` (`a.b.c`; a number part picks a list item), `None` when it is missing.
pub(crate) fn get<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(value, |at, part| match at {
        Value::Object(map) => map.get(part),
        Value::Array(items) => part.parse::<usize>().ok().and_then(|i| items.get(i)),
        _ => None,
    })
}

/// The value at `path` walking objects only.
pub(crate) fn get_field<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.')
        .try_fold(value, |at, part| at.as_object().and_then(|m| m.get(part)))
}

/// The value at `path` of an object, walking objects only.
pub(crate) fn get_in<'a>(map: &'a Map<String, Value>, path: &str) -> Option<&'a Value> {
    match path.split_once('.') {
        None => map.get(path),
        Some((head, rest)) => map.get(head).and_then(|v| get_field(v, rest)),
    }
}

/// `f` applied to the input's `value`: an object, or each object of a list (`too_large` past
/// `MAX_ITEMS`, `invalid_input` for an item that is not an object).
pub(crate) fn each_object(
    input: &Value,
    call: &Call<'_>,
    f: impl Fn(&Map<String, Value>) -> Map<String, Value>,
) -> Result<Value, BlokError> {
    match input.get("value") {
        Some(Value::Object(object)) => Ok(Value::Object(f(object))),
        Some(Value::Array(items)) => {
            limit(items.len(), "value", call)?;
            let mut out = Vec::with_capacity(items.len());
            for (i, item) in items.iter().enumerate() {
                let object = item.as_object().ok_or_else(|| {
                    call.fail("invalid_input", format!("value[{i}] is not an object."))
                })?;
                out.push(Value::Object(f(object)));
            }
            Ok(Value::Array(out))
        }
        _ => Err(call.fail(
            "invalid_input",
            "value must be an object or a list of objects.",
        )),
    }
}

/// Sets `path` in `map`, making the objects on the way (a value that is not an object on the
/// way is replaced).
pub(crate) fn set_field(map: &mut Map<String, Value>, path: &str, value: Value) {
    match path.split_once('.') {
        None => {
            map.insert(path.to_owned(), value);
        }
        Some((head, rest)) => {
            let next = map
                .entry(head.to_owned())
                .or_insert_with(|| Value::Object(Map::new()));
            if !next.is_object() {
                *next = Value::Object(Map::new());
            }
            if let Value::Object(inner) = next {
                set_field(inner, rest, value);
            }
        }
    }
}

/// Removes `path` from `map` (nothing when it is missing).
pub(crate) fn remove_field(map: &mut Map<String, Value>, path: &str) {
    match path.split_once('.') {
        None => {
            map.remove(path);
        }
        Some((head, rest)) => {
            if let Some(Value::Object(inner)) = map.get_mut(head) {
                remove_field(inner, rest);
            }
        }
    }
}

/// Whether two values are equal, numbers by value (`1` equals `1.0`).
pub(crate) fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => compare_numbers(x, y) == Ordering::Equal,
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        _ => a == b,
    }
}

fn compare_numbers(x: &serde_json::Number, y: &serde_json::Number) -> Ordering {
    if let (Some(p), Some(q)) = (x.as_i64(), y.as_i64()) {
        return p.cmp(&q);
    }
    if let (Some(p), Some(q)) = (x.as_u64(), y.as_u64()) {
        return p.cmp(&q);
    }
    let (p, q) = (x.as_f64().unwrap_or(0.0), y.as_f64().unwrap_or(0.0));
    p.partial_cmp(&q).unwrap_or(Ordering::Equal)
}

/// The order of two values of one kind (numbers, texts, booleans), `None` across kinds.
pub(crate) fn order(a: &Value, b: &Value) -> Option<Ordering> {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => Some(compare_numbers(x, y)),
        (Value::String(x), Value::String(y)) => Some(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        _ => None,
    }
}

/// A total order: booleans, then numbers, then texts, then lists, then objects (each kind in
/// its own order; lists and objects by their canonical text).
pub(crate) fn total_order(a: &Value, b: &Value) -> Ordering {
    let rank = |v: &Value| match v {
        Value::Null => 0,
        Value::Bool(_) => 1,
        Value::Number(_) => 2,
        Value::String(_) => 3,
        Value::Array(_) => 4,
        Value::Object(_) => 5,
    };
    order(a, b).unwrap_or_else(|| {
        rank(a)
            .cmp(&rank(b))
            .then_with(|| canonical(a).cmp(&canonical(b)))
    })
}

/// The canonical text of a value (RFC 8785 style): no spaces, object keys sorted by their
/// UTF-16 code units, so two equal values always give the same text.
pub(crate) fn canonical(value: &Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                if let Some(item) = map.get(key) {
                    write_canonical(item, out);
                }
            }
            out.push('}');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// A list of field paths given as one text or a list of texts.
pub(crate) fn paths(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::String(one)) => vec![one.clone()],
        Some(Value::Array(many)) => many
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

/// The schema of an input that names one field path or several.
pub(crate) fn paths_schema(description: &str) -> Value {
    paths_from(1, description)
}

/// [`paths_schema`] that also takes an empty list, as a query's rows may give.
pub(crate) fn any_paths_schema(description: &str) -> Value {
    paths_from(0, description)
}

fn paths_from(least: u8, description: &str) -> Value {
    serde_json::json!({
        "anyOf": [
            { "type": "string", "minLength": 1 },
            { "type": "array", "items": { "type": "string", "minLength": 1 }, "minItems": least }
        ],
        "description": description
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn paths_read_objects_and_list_items() {
        let v = json!({ "a": { "b": [ { "c": 1 } ] } });
        assert_eq!(get(&v, "a.b.0.c"), Some(&json!(1)));
        assert_eq!(get(&v, "a.x"), None);
        assert_eq!(get_field(&v, "a.b.0.c"), None);
        let mut map = Map::new();
        set_field(&mut map, "x.y", json!(2));
        remove_field(&mut map, "x.z");
        assert_eq!(Value::Object(map.clone()), json!({ "x": { "y": 2 } }));
        remove_field(&mut map, "x.y");
        assert_eq!(Value::Object(map), json!({ "x": {} }));
    }

    #[test]
    fn canonical_text_sorts_keys() {
        assert_eq!(
            canonical(&json!({ "b": [1, { "d": true, "c": null }], "a": "é" })),
            r#"{"a":"é","b":[1,{"c":null,"d":true}]}"#
        );
        assert!(same(&json!({ "n": 1 }), &json!({ "n": 1.0 })));
        assert_eq!(total_order(&json!(true), &json!(0)), Ordering::Less);
    }
}
