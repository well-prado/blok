//! The types a contract's JSON schemas describe, read once (BLOK-91): `blokctl check` writes them
//! for TypeScript (`.blok/node.d.ts`) and every polyglot language from this one walk, each with a
//! small emitter of its own.

use serde_json::Value;

use crate::contract::NodeContract;

/// What one JSON schema allows, as a type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shape {
    /// No `type` this walk understands: anything.
    Any,
    Null,
    Bool,
    Integer,
    Number,
    String,
    /// `enum`: exactly these values.
    Literals(Vec<Value>),
    Array(Box<Shape>),
    Object(ObjectShape),
    /// `anyOf`, `oneOf` or a list of `type`s.
    Union(Vec<Shape>),
}

/// An object's declared properties; `open` unless `additionalProperties` is `false`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectShape {
    pub fields: Vec<FieldShape>,
    pub open: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldShape {
    pub name: String,
    pub shape: Shape,
    pub required: bool,
}

/// A connection the contract declares, by handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionShape {
    pub handle: String,
    pub optional: bool,
}

/// Everything a handler's types come from: its input, output, error codes and connections, and
/// for a node that runs SQL the row each of the project's named queries returns (ADR 0046).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeTypes {
    pub id: String,
    pub input: Shape,
    pub output: Shape,
    pub errors: Vec<String>,
    pub connections: Vec<ConnectionShape>,
    /// `(query name under queries/, row shape)`, from `.blok/queries.json`.
    pub rows: Vec<(String, Shape)>,
}

impl NodeTypes {
    pub fn of(contract: &NodeContract) -> Self {
        let schema = |s| Shape::of(&serde_json::to_value(s).unwrap_or_default());
        Self {
            id: contract.id.clone(),
            input: schema(&contract.input),
            output: schema(&contract.output),
            errors: contract.errors.clone(),
            connections: contract
                .connections
                .iter()
                .map(|(handle, need)| ConnectionShape {
                    handle: handle.clone(),
                    optional: need.optional,
                })
                .collect(),
            rows: Vec::new(),
        }
    }

    /// These types with the rows of the project's queries, when the contract runs SQL (its
    /// `effects` name `db` or `db.read`); other nodes keep none.
    pub fn with_rows(mut self, contract: &NodeContract, rows: &[(String, Shape)]) -> Self {
        if contract.effects.iter().any(|e| e == "db" || e == "db.read") {
            self.rows = rows.to_vec();
        }
        self
    }
}

impl Shape {
    /// The shape of a JSON schema whose `$ref`s are already resolved.
    pub fn of(schema: &Value) -> Self {
        if let Some(values) = schema.get("enum").and_then(Value::as_array) {
            return Self::Literals(values.clone());
        }
        if let Some(options) = schema
            .get("anyOf")
            .or_else(|| schema.get("oneOf"))
            .and_then(Value::as_array)
        {
            return Self::Union(options.iter().map(Self::of).collect());
        }
        match schema.get("type") {
            Some(Value::Array(kinds)) => Self::Union(
                kinds
                    .iter()
                    .map(|k| kind(schema, k.as_str().unwrap_or_default()))
                    .collect(),
            ),
            Some(Value::String(k)) => kind(schema, k),
            _ if schema.get("properties").is_some() => kind(schema, "object"),
            _ => Self::Any,
        }
    }

    /// The shape without `null`, and whether `null` was one of its options.
    pub fn without_null(&self) -> (&Self, bool) {
        match self {
            Self::Union(options) => {
                let rest: Vec<&Self> = options.iter().filter(|s| **s != Self::Null).collect();
                match rest.as_slice() {
                    [one] => (one, rest.len() < options.len()),
                    _ => (self, false),
                }
            }
            _ => (self, false),
        }
    }
}

fn kind(schema: &Value, kind: &str) -> Shape {
    match kind {
        "string" => Shape::String,
        "integer" => Shape::Integer,
        "number" => Shape::Number,
        "boolean" => Shape::Bool,
        "null" => Shape::Null,
        "array" => Shape::Array(Box::new(schema.get("items").map_or(Shape::Any, Shape::of))),
        "object" => Shape::Object(object(schema)),
        _ => Shape::Any,
    }
}

fn object(schema: &Value) -> ObjectShape {
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let fields = schema
        .get("properties")
        .and_then(Value::as_object)
        .map(|props| {
            props
                .iter()
                .map(|(name, field)| FieldShape {
                    name: name.clone(),
                    shape: Shape::of(field),
                    required: required.contains(&name.as_str()),
                })
                .collect()
        })
        .unwrap_or_default();
    ObjectShape {
        fields,
        open: schema.get("additionalProperties") != Some(&Value::Bool(false)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_schema_reads_as_one_shape() {
        let shape = Shape::of(&json!({
            "type": "object", "additionalProperties": false, "required": ["id"],
            "properties": {
                "id": {"type": "string"},
                "tags": {"type": "array", "items": {"enum": ["a", "b"]}},
                "note": {"type": ["string", "null"]}
            }
        }));
        let Shape::Object(object) = shape else {
            panic!("not an object: {shape:?}")
        };
        assert!(!object.open);
        let by_name = |n: &str| object.fields.iter().find(|f| f.name == n).unwrap();
        assert_eq!(by_name("id").shape, Shape::String);
        assert!(by_name("id").required);
        assert_eq!(
            by_name("tags").shape,
            Shape::Array(Box::new(Shape::Literals(vec![json!("a"), json!("b")])))
        );
        assert_eq!(by_name("note").shape.without_null(), (&Shape::String, true));
        assert_eq!(Shape::of(&json!({})), Shape::Any);
    }
}
