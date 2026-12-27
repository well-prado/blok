//! What `blokctl new workflow` reads from the step's node, so the file it writes passes
//! `blokctl check` as it is: the inputs, the request's schema, the errors and the connections.

use blok_domain::{NodeContract, StepName};
use serde_json::{Map, Value, json};

/// The fields of a new workflow that follow from its node's contract. Empty for a node the
/// project does not have yet.
#[derive(Default)]
pub(crate) struct Wiring {
    pub description: Option<String>,
    /// `body` or `query` of the http trigger, with its schema.
    pub request: Option<(&'static str, Value)>,
    pub errors: Map<String, Value>,
    pub inputs: Map<String, Value>,
    pub connect: Map<String, Value>,
}

/// The step's name: the node's own (`${add.sum}` for `math/add@1`), or `main` where that is a
/// name templates keep for themselves (`http/request@1`).
pub(crate) fn step_name(node_id: &str) -> String {
    let bare = node_id.split('@').next().unwrap_or_default();
    let name = bare.rsplit('/').next().unwrap_or_default();
    StepName::parse(name).map_or_else(|_| "main".to_owned(), |n| n.as_str().to_owned())
}

/// What of `contract` a new workflow can fill by itself.
pub(crate) fn wire(contract: &NodeContract, method: &str, path: &str, own: bool) -> Wiring {
    if own || contract.effects.is_empty() {
        return wire_all(contract, method, path);
    }
    // A built-in node that acts (a query's name, an address to call) never takes from the caller
    // what the author must choose: only its errors are written.
    let errors = contract
        .errors
        .iter()
        .filter(|code| !contract.error_inputs.contains_key(*code))
        .map(|code| (code.clone(), json!(status_of(code, contract))))
        .collect();
    Wiring {
        errors,
        ..Wiring::default()
    }
}

/// Wires every input of `contract` to the request of `method path`: a `:name` of the path from
/// `params`, the others from the body, or from the query of a method that sends none.
fn wire_all(contract: &NodeContract, method: &str, path: &str) -> Wiring {
    let mut input = serde_json::to_value(&contract.input).unwrap_or_default();
    whole_numbers(&mut input);
    let props = input["properties"].as_object().cloned().unwrap_or_default();
    let params: Vec<&str> = path
        .split('/')
        .filter_map(|s| s.strip_prefix(':'))
        .collect();
    let from = if matches!(method, "GET" | "DELETE" | "HEAD") {
        "query"
    } else {
        "body"
    };
    let inputs = props
        .keys()
        .map(|name| {
            let root = if params.contains(&name.as_str()) {
                "params"
            } else {
                from
            };
            (name.clone(), Value::String(template(root, name)))
        })
        .collect();
    let stub = format!("Custom node {}.", contract.id);
    Wiring {
        description: Some(contract.description.clone()).filter(|d| !d.is_empty() && *d != stub),
        request: request_schema(&input, &props, &params).map(|schema| (from, schema)),
        errors: contract
            .errors
            .iter()
            .map(|code| (code.clone(), json!(status_of(code, contract))))
            .collect(),
        inputs,
        connect: contract
            .connections
            .iter()
            .filter(|(_, needs)| !needs.optional)
            .map(|(handle, _)| (handle.clone(), json!(handle)))
            .collect(),
    }
}

/// A limit reads as its contract wrote it: `100`, not the `100.0` it is kept as.
fn whole_numbers(value: &mut Value) {
    match value {
        Value::Number(n) => {
            if let Ok(whole) = format!("{n}").trim_end_matches(".0").parse::<i64>() {
                *value = json!(whole);
            }
        }
        Value::Array(list) => list.iter_mut().for_each(whole_numbers),
        Value::Object(map) => map.values_mut().for_each(whole_numbers),
        _ => {}
    }
}

fn template(root: &str, name: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if name.chars().all(plain) {
        format!("${{request.{root}.{name}}}")
    } else {
        format!("${{request.{root}['{name}']}}")
    }
}

/// The node's input without what the path gives; none when nothing is left to ask for.
fn request_schema(input: &Value, props: &Map<String, Value>, params: &[&str]) -> Option<Value> {
    let asked: Map<String, Value> = props
        .iter()
        .filter(|(name, _)| !params.contains(&name.as_str()))
        .map(|(name, schema)| (name.clone(), schema.clone()))
        .collect();
    if asked.is_empty() {
        return None;
    }
    let required: Vec<&Value> = input["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|name| name.as_str().is_some_and(|n| asked.contains_key(n)))
        .collect();
    let mut schema =
        json!({ "type": "object", "properties": asked, "additionalProperties": false });
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    Some(schema)
}

/// The status an error starts with, as Studio gives it too (`statusOf` in
/// `apps/studio/src/edit/statuses.ts`). On a node with a connection, a refused credential is the
/// app's and not the caller's, so it is never a 401.
fn status_of(code: &str, contract: &NodeContract) -> u16 {
    let outside = !contract.connections.is_empty();
    match code {
        "invalid_input" => 400,
        "unauthorized" | "forbidden" | "provider_rejected" | "maybe_sent" if outside => 502,
        "unauthorized" | "invalid_signature" => 401,
        "forbidden" => 403,
        "not_found" => 404,
        "conflict" => 409,
        "timeout" => 504,
        "rate_limited" | "quota_exceeded" if outside => 503,
        "rate_limited" | "quota_exceeded" => 429,
        "upstream_unavailable" => 503,
        "http_refused" | "http_lost" => 502,
        _ if contract.retryable.iter().any(|c| c == code) => 503,
        _ if code.ends_with("_not_found") => 404,
        _ => 422,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contract(raw: Value) -> NodeContract {
        serde_json::from_value(raw).unwrap()
    }

    #[test]
    fn inputs_come_from_the_path_and_the_query_of_a_get() {
        let node = contract(json!({
            "id": "shop/find@1",
            "input": { "type": "object", "properties": {
                "id": { "type": "string" }, "limit": { "type": "integer", "maximum": 100, "minimum": 0.5 }, "page[size]": { "type": "integer" }
            }, "required": ["id"] },
            "output": { "type": "object", "properties": {} },
            "errors": ["unauthorized", "out_of_stock", "shop_down"],
            "retryable": ["shop_down"],
            "connections": { "shop": { "provider": "shop" }, "cache": { "provider": "redis", "optional": true } }
        }));
        let wired = wire(&node, "GET", "/items/:id", true);
        assert_eq!(
            Value::Object(wired.inputs),
            json!({ "id": "${request.params.id}", "limit": "${request.query.limit}",
                "page[size]": "${request.query['page[size]']}" })
        );
        let (field, schema) = wired.request.unwrap();
        assert_eq!(field, "query");
        assert!(schema["properties"].get("id").is_none());
        let limit = &schema["properties"]["limit"];
        assert_eq!(limit["maximum"].to_string(), "100");
        assert_eq!(limit["minimum"].to_string(), "0.5");
        assert!(schema.get("required").is_none());
        assert_eq!(
            Value::Object(wired.errors),
            json!({ "unauthorized": 502, "out_of_stock": 422, "shop_down": 503 })
        );
        assert_eq!(Value::Object(wired.connect), json!({ "shop": "shop" }));
    }

    #[test]
    fn a_built_in_node_that_acts_never_takes_its_address_from_the_caller() {
        let call = blok_engine::system_contracts()
            .into_iter()
            .find(|c| c.id == "http/request@1")
            .unwrap();
        let wired = wire(&call, "POST", "/fetch", false);
        assert!(wired.inputs.is_empty() && wired.request.is_none());
        assert_eq!(wired.errors["http_lost"], 502);
    }

    #[test]
    fn a_step_never_takes_a_name_templates_keep() {
        assert_eq!(step_name("math/add@1"), "add");
        assert_eq!(step_name("http/request@1"), "main");
    }
}
