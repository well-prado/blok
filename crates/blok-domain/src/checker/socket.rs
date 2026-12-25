//! The nodes a Socket.IO namespace calls (blok.json `realtime.socketio`, ADR 0066).

use std::collections::BTreeMap;

use super::{NodeShape, misfit, unfit_guard};
use crate::schema::JsonSchema;

/// What a namespace gives its `connect` node beside `{ namespace, headers, auth }`.
#[derive(Debug)]
pub struct SocketAsked<'a> {
    /// The caller's address, as `ip`.
    pub ip: bool,
    /// The parameters of the client's `query` option, as `query`; a client may leave any out.
    pub query: &'a [String],
    /// The node's connections, bound as a step's `connect` binds them.
    pub bound: &'a BTreeMap<String, String>,
}

/// Why a node cannot let clients into a Socket.IO namespace (`connect`), if it cannot.
pub fn unfit_socket_connect(shape: &NodeShape, asked: &SocketAsked<'_>) -> Option<String> {
    let answers = [
        ("session", None),
        ("join", Some("array")),
        ("expiresAt", Some("integer")),
    ];
    // A client may give none of the parameters, or all: the input must take both.
    [Vec::new(), asked.query.to_vec()]
        .into_iter()
        .find_map(|carried| {
            let mut given = BTreeMap::from([
                ("namespace", JsonSchema::kind("string")),
                ("headers", JsonSchema::kind("object")),
                ("auth", JsonSchema::any()),
            ]);
            if asked.ip {
                given.insert("ip", JsonSchema::kind("string"));
            }
            if !asked.query.is_empty() {
                let text = |name: &String| (name.clone(), JsonSchema::kind("string"));
                let named = asked.query.iter().map(text).collect();
                given.insert("query", JsonSchema::object(named, carried).closed());
            }
            unfit(shape, given, &answers, asked.bound)
        })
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
    unfit(shape, given.into(), &answers, &BTreeMap::new())
}

/// Why a node cannot be told that a client left (`disconnect`), if it cannot. It writes, unlike
/// the others, but outside any run and maybe twice: what `db.touch` and `kv` allow.
pub fn unfit_socket_disconnect(
    shape: &NodeShape,
    bound: &BTreeMap<String, String>,
) -> Option<String> {
    let given = JsonSchema::object(
        BTreeMap::from([
            ("namespace".to_owned(), JsonSchema::kind("string")),
            ("session".to_owned(), JsonSchema::any()),
            ("others".to_owned(), JsonSchema::kind("integer")),
        ]),
        ["namespace", "session", "others"].map(str::to_owned).into(),
    )
    .closed();
    if let Some(why) = misfit(Some(&given), shape.input.as_ref(), "") {
        return Some(format!(
            "is called with {{ namespace, session, others }}, and its input does not take that: {why}"
        ));
    }
    let mut left = shape.clone();
    left.effects.retain(|effect| effect != "kv");
    let writes = left.effects.iter().find(|effect| *effect == "db");
    if writes.is_some() {
        return Some(
            "declares the effect \"db\": it is told outside any run and maybe twice, so its write is one that may be repeated; declare \"db.touch\"".to_owned(),
        );
    }
    unfit_guard(&left, bound, "a socket node")
}

/// `answers`: what the host reads of the output, each with the type it must have, if any.
fn unfit(
    shape: &NodeShape,
    given: BTreeMap<&str, JsonSchema>,
    answers: &[(&str, Option<&str>)],
    bound: &BTreeMap<String, String>,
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
    unfit_answer(shape, answers).or_else(|| unfit_guard(shape, bound, "a socket node"))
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

    const fn asked(ip: bool, query: &[String]) -> SocketAsked<'_> {
        const NONE: &BTreeMap<String, String> = &BTreeMap::new();
        SocketAsked {
            ip,
            query,
            bound: NONE,
        }
    }

    /// A node that checks a signed token reads its key from a connection, once it is bound.
    #[test]
    fn a_connect_node_may_read_a_secret_the_namespace_binds() {
        let contract: NodeContract = serde_json::from_value(json!({
            "id": "dev/x@1", "input": { "type": "object" }, "output": { "type": "object", "properties": {} },
            "connections": { "key": { "provider": "secret", "fields": ["value"] } }
        }))
        .unwrap();
        let shape = NodeShape::from(&contract);
        let why = unfit_socket_connect(&shape, &asked(false, &[])).unwrap();
        assert!(why.contains("needs the connection \"key\""), "{why}");
        let bound = BTreeMap::from([("key".to_owned(), "signing".to_owned())]);
        let with = SocketAsked {
            ip: false,
            query: &[],
            bound: &bound,
        };
        assert_eq!(unfit_socket_connect(&shape, &with), None);
    }

    #[test]
    fn a_socket_node_takes_what_the_host_sends_and_only_reads() {
        let any = json!({ "type": "object" });
        let read = json!(["db.read"]);
        let output = json!({ "type": "object", "additionalProperties": false, "properties": {
            "session": { "type": "object" }, "join": { "type": ["array", "null"] }, "expiresAt": { "type": "integer" } } });
        assert_eq!(
            unfit_socket_connect(&shape(&any, &output, &read), &asked(false, &[])),
            None
        );
        let query = json!({ "type": "object", "properties": { "query": { "type": "object",
            "additionalProperties": false, "properties": { "token": { "type": "string" } } } } });
        let token = ["token".to_owned()];
        let by_query = shape(&query, &output, &read);
        assert_eq!(unfit_socket_connect(&by_query, &asked(false, &token)), None);
        let other = ["session".to_owned()];
        assert!(unfit_socket_connect(&by_query, &asked(false, &other)).is_some());
        let by_ip = json!({ "type": "object", "required": ["ip"], "properties": { "ip": { "type": "string" } } });
        assert_eq!(
            unfit_socket_connect(&shape(&by_ip, &output, &read), &asked(true, &[])),
            None
        );
        // Each broken in one place.
        let why = |s: NodeShape| unfit_socket_connect(&s, &asked(false, &[])).unwrap();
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

    #[test]
    fn a_disconnect_node_writes_what_may_be_repeated() {
        let any = json!({ "type": "object" });
        let why = |input: &Value, effects: Value| {
            unfit_socket_disconnect(&shape(input, &any, &effects), &BTreeMap::new())
        };
        assert_eq!(why(&any, json!(["db.touch", "kv"])), None);
        assert!(why(&any, json!(["db"])).unwrap().contains("\"db.touch\""));
        assert!(why(&any, json!(["http"])).unwrap().contains("\"http\""));
        let picky = json!({ "type": "object", "required": ["user"], "properties": { "user": {} } });
        assert!(why(&picky, json!([])).unwrap().contains("has no \"user\""));
    }
}
