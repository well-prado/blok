//! `validate/schema@1`: whether a value fits an inline JSON Schema, with every problem by
//! field (`{path, message}`; the path is empty for the value itself, `items[2].sku` inside).
//! It uses the validator that checks node contracts and workflow bodies, so it knows the same
//! keywords: `type`, `enum`, `properties`, `required`, `additionalProperties`, `items`,
//! `anyOf`/`oneOf`/`allOf`, `minimum`/`maximum` (and exclusive), `minLength`/`maxLength`,
//! `pattern`, `minItems`/`maxItems` and `default` (filled into `value` when it fits).
//! `format` is an annotation, not checked. A schema with any other keyword (`$ref`, `const`,
//! ...) or a bad `pattern` fails with `invalid_schema` rather than passing values it cannot
//! check.

use std::sync::Arc;

use blok_domain::{BlokError, JsonSchema, NodeContract, validate_and_apply_defaults};
use serde_json::{Map, Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node};

pub const ID: &str = "validate/schema@1";

/// Input `{value, schema}`; output `{valid, errors, value}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Validates a value against an inline JSON Schema and lists the errors per field.",
            "input": { "type": "object", "additionalProperties": false, "required": ["value", "schema"],
                "properties": {
                    "value": { "description": "Any JSON value." },
                    "schema": { "type": "object", "description": "A JSON Schema (no $ref)." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["valid", "errors", "value"],
                "properties": {
                    "valid": { "type": "boolean" },
                    "errors": { "type": "array", "items": { "type": "object", "additionalProperties": false,
                        "required": ["path", "message"],
                        "properties": { "path": { "type": "string" }, "message": { "type": "string" } } } },
                    "value": { "description": "The value, with the schema's defaults filled in when it is valid." }
                } },
            "errors": ["invalid_schema"],
            "errorMeanings": { "invalid_schema": "The schema is not one this validator can check (unknown keyword, $ref, bad pattern or type)." }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

/// The keywords the validator checks, and annotations it may ignore.
const KNOWN: &[&str] = &[
    "type",
    "properties",
    "required",
    "items",
    "enum",
    "additionalProperties",
    "anyOf",
    "oneOf",
    "allOf",
    "description",
    "default",
    "format",
    "pattern",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
    "title",
    "$schema",
    "$id",
    "$comment",
    "examples",
    "deprecated",
    "readOnly",
    "writeOnly",
];

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let raw = input.get("schema").cloned().unwrap_or(Value::Null);
    supported(&raw, "schema").map_err(|why| call.fail("invalid_schema", why))?;
    let schema: JsonSchema = serde_json::from_value(raw)
        .map_err(|e| call.fail("invalid_schema", format!("The schema does not parse: {e}")))?;
    let value = input.get("value").cloned().unwrap_or(Value::Null);
    let (filled, problems) = match validate_and_apply_defaults(&schema, value.clone()) {
        Ok(filled) => (filled, String::new()),
        Err(joined) => (value.clone(), joined),
    };
    let errors: Vec<Value> = each_error(&problems)
        .into_iter()
        .map(|p| {
            let (path, message) = split(p);
            json!({ "path": path, "message": message })
        })
        .collect();
    let valid = errors.is_empty();
    Ok(json!({ "valid": valid, "errors": errors, "value": if valid { filled } else { value } }))
}

/// The validator's errors, which it joins with `; `: split where the next text starts an error
/// (a path and a message, or a message), so a `; ` inside a pattern stays in its message.
fn each_error(joined: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut from = 0;
    while let Some(at) = joined.get(from..).and_then(|t| t.find("; ")) {
        let next = from + at + 2;
        let rest = joined.get(next..).unwrap_or_default();
        let first = rest.split("; ").next().unwrap_or_default();
        if starts_error(rest) || !split(first).0.is_empty() {
            out.push(joined.get(start..from + at).unwrap_or_default());
            start = next;
        }
        from = next;
    }
    if start < joined.len() {
        out.push(joined.get(start..).unwrap_or_default());
    }
    out
}

const STARTS: &[&str] = &[
    "expected ",
    "value is not",
    "does not match",
    "matches more",
    "must ",
    "is required",
    "is not allowed",
];

fn starts_error(text: &str) -> bool {
    STARTS.iter().any(|s| text.starts_with(s))
}

/// A validator error (`path: message`, or a bare message at the root) as its two parts.
fn split(text: &str) -> (&str, &str) {
    let mut from = 0;
    while let Some(at) = text.get(from..).and_then(|t| t.find(": ")) {
        let path = text.get(..from + at).unwrap_or_default();
        let rest = text.get(from + at + 2..).unwrap_or_default();
        if starts_error(rest) {
            return (path, rest);
        }
        from += at + 2;
    }
    ("", text)
}

/// `Err` naming the first keyword the validator would not check.
fn supported(schema: &Value, at: &str) -> Result<(), String> {
    let Some(map) = schema.as_object() else {
        return Err(format!("{at} is not a schema object."));
    };
    if let Some(key) = map.keys().find(|k| !KNOWN.contains(&k.as_str())) {
        return Err(format!(
            "{at} uses \"{key}\", which this validator does not check."
        ));
    }
    if let Some(Value::String(pattern)) = map.get("pattern")
        && let Err(e) = regex::Regex::new(pattern)
    {
        return Err(format!("{at}.pattern is not a valid pattern: {e}"));
    }
    let children = |key: &str| -> Vec<(String, &Value)> {
        match map.get(key) {
            Some(Value::Array(all)) => all
                .iter()
                .enumerate()
                .map(|(i, s)| (format!("{at}.{key}[{i}]"), s))
                .collect(),
            Some(v @ Value::Object(_)) => vec![(format!("{at}.{key}"), v)],
            _ => Vec::new(),
        }
    };
    let empty = Map::new();
    let props = map
        .get("properties")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let mut all: Vec<(String, &Value)> = props
        .iter()
        .map(|(k, s)| (format!("{at}.properties.{k}"), s))
        .collect();
    for key in ["items", "additionalProperties", "anyOf", "oneOf", "allOf"] {
        all.extend(children(key));
    }
    all.into_iter()
        .try_for_each(|(path, s)| supported(s, &path))
}
