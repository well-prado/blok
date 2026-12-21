//! What the macros' code calls. Not an API.
use std::collections::BTreeMap;

use blok_domain::BlokError;
pub use blok_domain::{JsonSchema, NodeContract, Workflow as WorkflowIr};
use serde_json::Value;

use crate::node::Node;

/// A type with no value: a function that takes one can never be called.
#[derive(Debug, Clone, Copy)]
pub enum Never {}

/// A read in the type-checked copy of a workflow body: copies `T` without moving it.
pub fn val<T>(_read: &T, never: Never) -> T {
    match never {}
}

/// A struct's closed schema from its fields: (name, schema, optional).
pub fn object(fields: Vec<(&str, JsonSchema, bool)>) -> JsonSchema {
    let required = fields
        .iter()
        .filter(|(_, _, optional)| !optional)
        .map(|(name, _, _)| (*name).to_owned())
        .collect();
    let properties: BTreeMap<String, JsonSchema> = fields
        .into_iter()
        .map(|(name, schema, _)| (name.to_owned(), schema))
        .collect();
    JsonSchema::object(properties, required).closed()
}

pub fn contract<N: Node>(errors: &[&str], effects: &[&str], retries: Option<u32>) -> NodeContract {
    let mut contract = NodeContract::new(
        N::ID,
        <N::Input as crate::Shape>::schema(),
        <N::Output as crate::Shape>::schema(),
    );
    contract.errors = errors.iter().map(|e| (*e).to_owned()).collect();
    contract.effects = effects.iter().map(|e| (*e).to_owned()).collect();
    contract.retries = retries;
    contract
}

/// The graph a `#[workflow]` lowered to, with each node path replaced by that node's id.
pub fn workflow_from(ir: &str, nodes: &[(&str, &str)]) -> Result<WorkflowIr, BlokError> {
    let invalid = |e: serde_json::Error| BlokError::unexpected(e.to_string(), "workflow");
    let mut value: Value = serde_json::from_str(ir).map_err(invalid)?;
    resolve(&mut value, nodes);
    serde_json::from_value(value).map_err(invalid)
}

fn resolve(value: &mut Value, nodes: &[(&str, &str)]) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(node)) = map.get_mut("node")
                && let Some((_, id)) = nodes.iter().find(|(path, _)| path == node)
            {
                (*id).clone_into(node);
            }
            map.values_mut().for_each(|v| resolve(v, nodes));
        }
        Value::Array(items) => items.iter_mut().for_each(|v| resolve(v, nodes)),
        _ => {}
    }
}
