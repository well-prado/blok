//! The nodes a Socket.IO namespace calls (blok.json `realtime.socketio`, ADR 0066).

use std::collections::BTreeMap;

use super::{NodeShape, misfit, unfit_guard};
use crate::schema::JsonSchema;

/// Why a node cannot let clients into a Socket.IO namespace (`connect`), if it cannot; `ip`: it
/// is given the caller's address too.
pub fn unfit_socket_connect(shape: &NodeShape, ip: bool) -> Option<String> {
    let mut given = BTreeMap::from([
        ("namespace", JsonSchema::kind("string")),
        ("headers", JsonSchema::kind("object")),
        ("auth", JsonSchema::any()),
    ]);
    if ip {
        given.insert("ip", JsonSchema::kind("string"));
    }
    let answers = [
        ("session", None),
        ("join", Some("array")),
        ("expiresAt", Some("integer")),
    ];
    unfit(shape, given, &answers)
}

/// Why a node cannot answer an event of a Socket.IO client (`on`), if it cannot.
pub fn unfit_socket_event(shape: &NodeShape) -> Option<String> {
    let given = [
        ("namespace", JsonSchema::kind("string")),
        ("event", JsonSchema::kind("string")),
        ("args", JsonSchema::kind("array")),
        ("session", JsonSchema::any()),
    ];
    let answers = [
        ("join", Some("array")),
        ("leave", Some("array")),
        ("ack", None),
    ];
    unfit(shape, given.into(), &answers)
}

/// `answers`: what the host reads of the output, each with the type it must have, if any.
fn unfit(
    shape: &NodeShape,
    given: BTreeMap<&str, JsonSchema>,
    answers: &[(&str, Option<&str>)],
) -> Option<String> {
    let names: Vec<String> = given.keys().map(ToString::to_string).collect();
    let listed = names.join(", ");
    let props = given.into_iter().map(|(key, s)| (key.to_owned(), s));
    let given = JsonSchema::object(props.collect(), names).closed();
    if let Some(why) = misfit(Some(&given), shape.input.as_ref(), "") {
        return Some(format!(
            "is called with {{ {listed} }}, and its input does not take that: {why}"
        ));
    }
    unfit_answer(shape, answers).or_else(|| unfit_guard(shape, &BTreeMap::new(), "a socket node"))
}

fn unfit_answer(shape: &NodeShape, answers: &[(&str, Option<&str>)]) -> Option<String> {
    let output = shape.output.as_ref()?;
    for (key, schema) in output.properties.iter().flatten() {
        let Some((_, wanted)) = answers.iter().find(|(name, _)| name == key) else {
            let names: Vec<&str> = answers.iter().map(|(name, _)| *name).collect();
            return Some(format!(
                "returns \"{key}\", which nothing reads: a socket node returns {}",
                names.join(", ")
            ));
        };
        let (Some(wanted), Some(kinds)) = (wanted, schema.kinds()) else {
            continue;
        };
        if kinds.iter().any(|kind| kind != wanted && *kind != "null") {
            return Some(format!("must return \"{key}\" as {wanted} or null"));
        }
    }
    None
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::contract::NodeContract;

    fn shape(input: &Value, output: &Value, effects: &Value) -> NodeShape {
        let contract: NodeContract = serde_json::from_value(json!({
            "id": "dev/x@1", "input": input, "output": output, "effects": effects
        }))
        .unwrap();
        NodeShape::from(&contract)
    }

    #[test]
    fn a_socket_node_takes_what_the_host_sends_and_only_reads() {
        let any = json!({ "type": "object" });
        let read = json!(["db.read"]);
        let output = json!({ "type": "object", "additionalProperties": false, "properties": {
            "session": { "type": "object" }, "join": { "type": ["array", "null"] }, "expiresAt": { "type": "integer" } } });
        assert_eq!(
            unfit_socket_connect(&shape(&any, &output, &read), false),
            None
        );
        let by_ip = json!({ "type": "object", "required": ["ip"], "properties": { "ip": { "type": "string" } } });
        assert_eq!(
            unfit_socket_connect(&shape(&by_ip, &output, &read), true),
            None
        );
        // Each broken in one place.
        let why = |s: NodeShape| unfit_socket_connect(&s, false).unwrap();
        assert!(why(shape(&by_ip, &output, &read)).contains("has no \"ip\""));
        let picky = json!({ "type": "object", "required": ["token"], "properties": { "token": { "type": "string" } } });
        assert!(why(shape(&picky, &output, &read)).contains("has no \"token\""));
        let narrow = json!({ "type": "object", "additionalProperties": false, "properties": { "namespace": { "type": "string" } } });
        assert!(why(shape(&narrow, &output, &read)).contains("not taken there"));
        let extra = json!({ "type": "object", "properties": { "ok": { "type": "boolean" } } });
        assert!(why(shape(&any, &extra, &read)).contains("returns \"ok\""));
        let text = json!({ "type": "object", "properties": { "expiresAt": { "type": "string" } } });
        assert!(why(shape(&any, &text, &read)).contains("\"expiresAt\" as integer"));
        assert!(why(shape(&any, &output, &json!(["db"]))).contains("may only read"));

        let answer = json!({ "type": "object", "properties": { "join": { "type": "array" }, "leave": { "type": "array" }, "ack": {} } });
        assert_eq!(unfit_socket_event(&shape(&any, &answer, &read)), None);
        assert!(unfit_socket_event(&shape(&any, &output, &read)).is_some());
    }
}
