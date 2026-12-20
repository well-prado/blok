//! `text/template@1`: a short text with `{{field}}` filled from `data` (an e-mail subject, an
//! SMS, a push title): `{{ name }}` or `{{order.id}}` (a dotted path), nothing else, no logic and
//! no escaping (use `render/template@1` for a page or an HTML body). A number or boolean is
//! written as JSON writes it, `null` as nothing; an object or a list fails with `invalid_value`.
//! A field `data` lacks fails with `missing_field` unless `missing` is `"empty"` or `"keep"`.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, opt_text, text};

pub const ID: &str = "text/template@1";

/// Input `{template, data?, missing?}`; output `{text}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Fills {{field}} placeholders of a short text (subject, SMS) from data; no logic, no escaping.",
            "input": { "type": "object", "additionalProperties": false, "required": ["template"],
                "properties": {
                    "template": { "type": "string", "maxLength": 100_000 },
                    "data": { "type": "object", "default": {} },
                    "missing": { "type": "string", "enum": ["error", "empty", "keep"], "default": "error",
                        "description": "A field data lacks: fail with missing_field, write nothing, or keep the {{placeholder}}." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["text"],
                "properties": { "text": { "type": "string" } } },
            "errors": ["invalid_template", "missing_field", "invalid_value"],
            "errorMeanings": {
                "invalid_template": "A {{ is not closed by }}, or a placeholder names no field.",
                "missing_field": "A placeholder names a field data does not have (and missing is \"error\").",
                "invalid_value": "A placeholder names an object or a list, which has no text form."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let template = text(input, "template");
    let data = input.get("data").unwrap_or(&Value::Null);
    let missing = opt_text(input, "missing").unwrap_or("error");
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let after = &rest[open + 2..];
        let Some(close) = after.find("}}") else {
            return Err(call.fail("invalid_template", "A {{ has no closing }}."));
        };
        let path = after[..close].trim();
        if path.is_empty() || path.contains(char::is_whitespace) {
            let why = format!("{{{{{}}}}} does not name a field.", &after[..close]);
            return Err(call.fail("invalid_template", why));
        }
        match lookup(data, path) {
            Some(value) => out.push_str(&value_text(value, path, call)?),
            None if missing == "empty" => {}
            None if missing == "keep" => out.push_str(&rest[open..open + 4 + close]),
            None => {
                let why = format!("data has no field \"{path}\".");
                return Err(call.fail("missing_field", why));
            }
        }
        rest = &after[close + 2..];
    }
    out.push_str(rest);
    Ok(json!({ "text": out }))
}

/// The value at a dotted `path` of `data` (`order.items.0.name` reads list items by index).
fn lookup<'a>(data: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(data, |at, key| match at {
        Value::Object(map) => map.get(key),
        Value::Array(items) => key.parse::<usize>().ok().and_then(|i| items.get(i)),
        _ => None,
    })
}

fn value_text(value: &Value, path: &str, call: &Call<'_>) -> Result<String, BlokError> {
    match value {
        Value::String(s) => Ok(s.clone()),
        Value::Null => Ok(String::new()),
        Value::Number(_) | Value::Bool(_) => Ok(value.to_string()),
        Value::Object(_) | Value::Array(_) => {
            let why = format!("\"{path}\" is an object or a list, not a text.");
            Err(call.fail("invalid_value", why))
        }
    }
}
