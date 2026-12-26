//! The published JSON Schemas of the files a BLOK app is written in, version 1: a workflow, a node
//! contract, `blok.json`, a node's `<name>.test.json` and a dashboard.
//!
//! They are frozen: `schemas/v1/*.schema.json` at the repository's root is what these functions
//! return, and a test fails when the two differ. Within v1 a minor release may only add an
//! optional field, an enum value or a description; a patch release may only fix a description or
//! a schema that refused a file the loader accepts. Removing a field, making one required or
//! narrowing a type is v2 (`docs/reference/schemas.md`).

use serde_json::{Map, Value, json};

mod blok_json;
mod contract;
mod dashboard;
mod edge;
mod node_test;
mod workflow;
mod workflow_parts;

pub use blok_json::blok_json_v1;
pub use contract::contract_v1;
pub use dashboard::{DASHBOARD_PANEL_TYPES, dashboard_v1};
pub use edge::edge_v1;
pub use node_test::node_test_v1;
pub use workflow::{http_response_schema, http_trigger_schema, workflow_v1};

/// Where the v1 schemas are published; each `$id` is this plus `<name>.schema.json`.
pub const SCHEMA_BASE_V1: &str =
    "https://raw.githubusercontent.com/well-prado/blok/main/schemas/v1/";

/// The JSON Schema dialect every BLOK schema is written in.
pub const DIALECT: &str = "https://json-schema.org/draft/2020-12/schema";

/// The `$id` of a v1 schema by its file stem (`workflow`, `contract`, `blok`, `node-test`).
pub fn schema_id_v1(name: &str) -> String {
    format!("{SCHEMA_BASE_V1}{name}.schema.json")
}

/// Every v1 schema with its file stem, in the order the reference lists them.
pub fn all_v1() -> Vec<(&'static str, Value)> {
    vec![
        ("blok", blok_json_v1()),
        ("workflow", workflow_v1()),
        ("contract", contract_v1()),
        ("node-test", node_test_v1()),
        ("dashboard", dashboard_v1()),
        ("edge", edge_v1()),
    ]
}

/// The head every v1 schema document starts with.
fn document(name: &str, title: &str, description: &str) -> Map<String, Value> {
    let mut doc = Map::new();
    doc.insert("$schema".to_owned(), json!(DIALECT));
    doc.insert("$id".to_owned(), json!(schema_id_v1(name)));
    doc.insert("title".to_owned(), json!(title));
    doc.insert("description".to_owned(), json!(description));
    doc
}

pub(crate) fn string(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

pub(crate) fn boolean(description: &str) -> Value {
    json!({ "type": "boolean", "description": description })
}

pub(crate) fn strings(description: &str) -> Value {
    json!({ "type": "array", "items": { "type": "string" }, "description": description })
}

/// An object whose keys the user picks, each value of the given schema.
pub(crate) fn map_of(values: Value, description: &str) -> Value {
    let mut out = Map::new();
    out.insert("type".to_owned(), json!("object"));
    out.insert("additionalProperties".to_owned(), values);
    out.insert("description".to_owned(), json!(description));
    Value::Object(out)
}

/// A closed object: a key it does not name is an error.
pub(crate) fn closed(description: &str, properties: Value, required: &[&str]) -> Value {
    let mut out = Map::new();
    out.insert("type".to_owned(), json!("object"));
    out.insert("description".to_owned(), json!(description));
    out.insert("additionalProperties".to_owned(), json!(false));
    out.insert("properties".to_owned(), properties);
    if !required.is_empty() {
        out.insert("required".to_owned(), json!(required));
    }
    Value::Object(out)
}

/// A JSON Schema written inside a BLOK file (a contract's `input`, a trigger's `body`).
pub(crate) fn user_schema(description: &str) -> Value {
    json!({
        "type": "object",
        "description": format!(
            "{description} A JSON Schema: BLOK reads type, properties, required, items, enum, \
             additionalProperties, anyOf, oneOf, allOf, description, default, format, pattern, \
             minimum, maximum, exclusiveMinimum, exclusiveMaximum, minLength, maxLength, \
             minItems and maxItems, and a $ref to a file under the project's schemas/ folder."
        )
    })
}

/// The `"$schema"` key a file may carry so an editor finds its schema.
pub(crate) fn schema_key() -> Value {
    string(
        "The schema this file follows, for editors: the published URL of this schema or a path to \
         a copy (a workflow uses .blok/project-workflow.schema.json, which blokctl writes). BLOK \
         ignores the value.",
    )
}

/// A duration such as `500ms`, `30s`, `5m`, `2h` or `1d`.
pub(crate) fn duration(description: &str) -> Value {
    json!({
        "type": "string",
        "pattern": "^\\s*[0-9]+\\s*(ms|s|m|h|d)\\s*$",
        "description": description
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// BLOK-429: a reader compares BLOK with others by this table.
    #[test]
    fn the_concepts_page_names_every_trigger() {
        let page = include_str!("../../../../docs/concepts.md");
        let table = page.split("## Trigger").nth(1).unwrap();
        let table = table.split("\n## ").next().unwrap();
        let named: std::collections::BTreeSet<&str> = table
            .lines()
            .filter_map(|line| line.strip_prefix("| `")?.split('`').next())
            .collect();
        let schema = super::workflow::workflow_v1();
        let known = schema["$defs"]["trigger"]["properties"].as_object();
        assert_eq!(named, known.unwrap().keys().map(String::as_str).collect());
    }

    #[test]
    fn every_schema_names_its_version_and_dialect() {
        for (name, schema) in all_v1() {
            assert_eq!(schema["$schema"], DIALECT);
            let id = schema["$id"].as_str().unwrap();
            assert!(id.ends_with(&format!("/v1/{name}.schema.json")), "{id}");
            assert!(schema["title"].as_str().unwrap().contains("v1"));
        }
    }
}
