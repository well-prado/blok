//! `data/filter@1`: the items of a list that match a declarative condition, never code:
//! `{field, op, value}` (op `eq`, `ne`, `gt`, `gte`, `lt`, `lte`, `in`, `contains`, `exists`),
//! or `{and: [..]}`, `{or: [..]}`, `{not: ..}` of conditions. `field` is a path (`a.b.c`, a
//! number part picks a list item); a missing field reads as null. `gt`..`lte` compare numbers
//! with numbers and texts with texts (anything else does not match); `contains` looks for a
//! text inside a text or an item in a list; `exists` (value `true` by default) matches a field
//! that is present and not null.

use std::cmp::Ordering;
use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node};
use crate::stdlib_data::{get, list, order, same};

pub const ID: &str = "data/filter@1";

/// How deep `and`/`or`/`not` may nest.
const MAX_DEPTH: usize = 32;

/// Input `{items, where}`; output `{items, count}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Keeps the items of a list that match a condition ({field, op, value}, combined with and/or/not).",
            "input": { "type": "object", "additionalProperties": false, "required": ["items", "where"],
                "properties": {
                    "items": { "type": "array", "description": "Up to 10000 items." },
                    "where": { "type": "object", "description": "{field, op, value} or {and: [..]} / {or: [..]} / {not: {..}}." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["items", "count"],
                "properties": {
                    "items": { "type": "array" },
                    "count": { "type": "integer" }
                } },
            "errors": ["too_large", "invalid_condition"],
            "errorMeanings": {
                "too_large": "The list has more than 10000 items.",
                "invalid_condition": "The condition is not {field, op, value} or and/or/not of conditions."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let items = list(input, "items", call)?;
    let cond = condition(input.get("where").unwrap_or(&Value::Null), 0)
        .map_err(|why| call.fail("invalid_condition", why))?;
    let kept: Vec<Value> = items.iter().filter(|i| cond.test(i)).cloned().collect();
    Ok(json!({ "count": kept.len(), "items": kept }))
}

#[derive(Clone, Copy)]
enum Op {
    Eq,
    Ne,
    Gt,
    Gte,
    Lt,
    Lte,
    In,
    Contains,
    Exists,
}

/// A parsed condition.
enum Cond {
    All(Vec<Cond>),
    Any(Vec<Cond>),
    Not(Box<Cond>),
    Test { field: String, op: Op, value: Value },
}

fn condition(value: &Value, depth: usize) -> Result<Cond, String> {
    if depth > MAX_DEPTH {
        return Err(format!("Conditions nest more than {MAX_DEPTH} deep."));
    }
    let Some(map) = value.as_object() else {
        return Err("A condition must be an object.".to_owned());
    };
    let many = |v: &Value| -> Result<Vec<Cond>, String> {
        v.as_array()
            .ok_or_else(|| "and/or take a list of conditions.".to_owned())?
            .iter()
            .map(|c| condition(c, depth + 1))
            .collect()
    };
    if map.len() == 1 {
        if let Some(v) = map.get("and") {
            return Ok(Cond::All(many(v)?));
        }
        if let Some(v) = map.get("or") {
            return Ok(Cond::Any(many(v)?));
        }
        if let Some(v) = map.get("not") {
            return Ok(Cond::Not(Box::new(condition(v, depth + 1)?)));
        }
    }
    test(map)
}

fn test(map: &serde_json::Map<String, Value>) -> Result<Cond, String> {
    if let Some(extra) = map
        .keys()
        .find(|k| !["field", "op", "value"].contains(&k.as_str()))
    {
        return Err(format!(
            "\"{extra}\" is not field, op or value (nor and/or/not alone)."
        ));
    }
    let field = map
        .get("field")
        .and_then(Value::as_str)
        .filter(|f| !f.is_empty())
        .ok_or_else(|| "A condition needs a field (a path like a.b.c).".to_owned())?;
    let name = map.get("op").and_then(Value::as_str).unwrap_or_default();
    let op = match name {
        "eq" => Op::Eq,
        "ne" => Op::Ne,
        "gt" => Op::Gt,
        "gte" => Op::Gte,
        "lt" => Op::Lt,
        "lte" => Op::Lte,
        "in" => Op::In,
        "contains" => Op::Contains,
        "exists" => Op::Exists,
        _ => {
            return Err(format!(
                "\"{name}\" is not an op: eq, ne, gt, gte, lt, lte, in, contains or exists."
            ));
        }
    };
    let value = map.get("value").cloned().unwrap_or(Value::Null);
    match (op, &value) {
        (Op::In, v) if !v.is_array() => Err(format!("{field}: in takes a list value.")),
        (Op::Exists, v) if !v.is_null() && !v.is_boolean() => {
            Err(format!("{field}: exists takes true or false."))
        }
        _ => Ok(Cond::Test {
            field: field.to_owned(),
            op,
            value,
        }),
    }
}

impl Cond {
    fn test(&self, item: &Value) -> bool {
        match self {
            Self::All(all) => all.iter().all(|c| c.test(item)),
            Self::Any(any) => any.iter().any(|c| c.test(item)),
            Self::Not(inner) => !inner.test(item),
            Self::Test { field, op, value } => {
                let got = get(item, field).unwrap_or(&Value::Null);
                check(*op, got, value)
            }
        }
    }
}

fn check(op: Op, got: &Value, value: &Value) -> bool {
    let cmp = |want: &[Ordering]| order(got, value).is_some_and(|o| want.contains(&o));
    match op {
        Op::Eq => same(got, value),
        Op::Ne => !same(got, value),
        Op::Gt => cmp(&[Ordering::Greater]),
        Op::Gte => cmp(&[Ordering::Greater, Ordering::Equal]),
        Op::Lt => cmp(&[Ordering::Less]),
        Op::Lte => cmp(&[Ordering::Less, Ordering::Equal]),
        Op::In => value
            .as_array()
            .is_some_and(|all| all.iter().any(|v| same(got, v))),
        Op::Contains => match (got, value) {
            (Value::String(text), Value::String(part)) => text.contains(part.as_str()),
            (Value::Array(all), v) => all.iter().any(|x| same(x, v)),
            _ => false,
        },
        Op::Exists => got.is_null() != value.as_bool().unwrap_or(true),
    }
}
