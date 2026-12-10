//! Deterministic `snake_case` ⇄ `camelCase` JSON key converters for Python `BlokModel` interop.

use serde_json::{Map, Value};

/// Converts `snake_case` identifiers (e.g. `order_id`, `max_retry_count`) to `camelCase`.
pub fn to_camel_case(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut upper_next = false;
    for ch in input.chars() {
        if ch == '_' {
            if !out.is_empty() {
                upper_next = true;
            }
        } else if upper_next {
            for up in ch.to_uppercase() {
                out.push(up);
            }
            upper_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

/// Converts `camelCase` identifiers (e.g. `orderId`, `maxRetryCount`) to `snake_case`.
pub fn to_snake_case(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 4);
    for (idx, ch) in input.chars().enumerate() {
        if ch.is_uppercase() {
            if idx > 0 {
                out.push('_');
            }
            for low in ch.to_lowercase() {
                out.push(low);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Recursively transforms all object keys in a JSON value from `snake_case` to `camelCase`.
pub fn map_json_keys_to_camel(value: &Value) -> Value {
    map_keys(value, to_camel_case)
}

/// Recursively transforms all object keys in a JSON value from `camelCase` to `snake_case`.
pub fn map_json_keys_to_snake(value: &Value) -> Value {
    map_keys(value, to_snake_case)
}

fn map_keys(value: &Value, transform: fn(&str) -> String) -> Value {
    match value {
        Value::Object(map) => {
            let mut next = Map::with_capacity(map.len());
            for (k, v) in map {
                next.insert(transform(k), map_keys(v, transform));
            }
            Value::Object(next)
        }
        Value::Array(items) => Value::Array(items.iter().map(|i| map_keys(i, transform)).collect()),
        other => other.clone(),
    }
}
