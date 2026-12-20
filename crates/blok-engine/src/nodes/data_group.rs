//! `data/group@1`: a list grouped by the value of one field (a path; a missing field groups
//! under null), groups in the order their first item appears. Each group gives its `key`, its
//! `count`, the `sum` of a numeric field when `sum` names one (null and missing values count
//! as nothing; integers stay exact) and its `items` unless `includeItems` is false.

use std::collections::HashMap;
use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Map, Number, Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, opt_text, text};
use crate::stdlib_data::{canonical, get, list};

pub const ID: &str = "data/group@1";

/// Input `{items, by, sum?, includeItems?}`; output `{groups, count}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Groups a list by a field, with each group's count, optional sum of a numeric field, and items.",
            "input": { "type": "object", "additionalProperties": false, "required": ["items", "by"],
                "properties": {
                    "items": { "type": "array", "description": "Up to 10000 items." },
                    "by": { "type": "string", "minLength": 1, "description": "The field path to group by." },
                    "sum": { "type": "string", "minLength": 1, "description": "A numeric field path to add up in each group." },
                    "includeItems": { "type": "boolean", "default": true }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["groups", "count"],
                "properties": {
                    "groups": { "type": "array", "items": { "type": "object", "additionalProperties": false,
                        "required": ["key", "count"],
                        "properties": {
                            "key": { "description": "The field's value (null for items without it)." },
                            "count": { "type": "integer" },
                            "sum": { "type": "number" },
                            "items": { "type": "array" }
                        } } },
                    "count": { "type": "integer", "description": "How many groups." }
                } },
            "errors": ["too_large", "not_a_number"],
            "errorMeanings": {
                "too_large": "The list has more than 10000 items.",
                "not_a_number": "An item's sum field holds something other than a number or null."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

struct Group {
    key: Value,
    items: Vec<Value>,
    sum: Sum,
}

#[derive(Clone, Copy)]
enum Sum {
    Int(i64),
    Float(f64),
}

impl Sum {
    #[allow(clippy::cast_precision_loss)] // past i64 a sum is a float anyway
    fn add(self, n: &Number) -> Self {
        match (self, n.as_i64()) {
            (Self::Int(a), Some(b)) => a
                .checked_add(b)
                .map_or(Self::Float(a as f64 + b as f64), Self::Int),
            (Self::Int(a), None) => Self::Float(a as f64 + n.as_f64().unwrap_or(0.0)),
            (Self::Float(a), _) => Self::Float(a + n.as_f64().unwrap_or(0.0)),
        }
    }

    fn json(self) -> Value {
        match self {
            Self::Int(n) => Value::from(n),
            Self::Float(f) => Number::from_f64(f).map_or(Value::Null, Value::Number),
        }
    }
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let items = list(input, "items", call)?;
    let by = text(input, "by");
    let sum = opt_text(input, "sum");
    let with_items = input
        .get("includeItems")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let mut groups: Vec<Group> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for (i, item) in items.iter().enumerate() {
        let key = get(item, by).cloned().unwrap_or(Value::Null);
        let at = *index.entry(canonical(&key)).or_insert_with(|| {
            groups.push(Group {
                key,
                items: Vec::new(),
                sum: Sum::Int(0),
            });
            groups.len() - 1
        });
        let Some(group) = groups.get_mut(at) else {
            continue;
        };
        if let Some(field) = sum {
            match get(item, field) {
                None | Some(Value::Null) => {}
                Some(Value::Number(n)) => group.sum = group.sum.add(n),
                Some(_) => {
                    let why = format!("items[{i}].{field} is not a number.");
                    return Err(call.fail("not_a_number", why));
                }
            }
        }
        group.items.push(item.clone());
    }
    let out: Vec<Value> = groups
        .into_iter()
        .map(|g| {
            let mut map = Map::new();
            map.insert("key".to_owned(), g.key);
            map.insert("count".to_owned(), Value::from(g.items.len()));
            if sum.is_some() {
                map.insert("sum".to_owned(), g.sum.json());
            }
            if with_items {
                map.insert("items".to_owned(), Value::Array(g.items));
            }
            Value::Object(map)
        })
        .collect();
    Ok(json!({ "count": out.len(), "groups": out }))
}
