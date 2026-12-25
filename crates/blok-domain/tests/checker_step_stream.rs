//! `trigger.http.stream` and a step's `stream` (ADR 0071): what `blokctl check` refuses.
#![allow(clippy::unwrap_used)]

use blok_domain::{Workflow, check_workflows};
use serde_json::{Value, json};

fn node(id: &str, more: &Value) -> (String, blok_domain::NodeContract) {
    let mut contract = json!({
        "id": id, "input": { "type": "object" },
        "output": { "type": "object", "additionalProperties": false, "properties": { "text": { "type": "string" } } }
    });
    let fields = contract.as_object_mut().unwrap();
    fields.extend(more.as_object().unwrap().clone());
    (id.to_owned(), serde_json::from_value(contract).unwrap())
}

fn check(workflows: &[(&str, Value)]) -> String {
    let piece = json!({ "writes": { "type": "object", "additionalProperties": false,
        "properties": { "text": { "type": "string" } } } });
    let contracts = [node("ai/ask@1", &piece), node("dev/plain@1", &json!({}))];
    let set: Vec<(String, Workflow)> = workflows
        .iter()
        .map(|(id, wf)| {
            (
                (*id).to_owned(),
                serde_json::from_value(wf.clone()).unwrap(),
            )
        })
        .collect();
    check_workflows(&set, &contracts.into()).0.join(" | ")
}

fn route(more: &Value) -> Value {
    let mut wf = json!({
        "name": "answers/ask",
        "trigger": { "http": { "method": "POST", "path": "/ask", "stream": {} } },
        "steps": [
            { "name": "who", "node": "dev/plain@1" },
            { "name": "said", "node": "ai/ask@1", "stream": { "data": "${chunk.text}", "event": "delta" } }
        ],
        "result": { "events": [{ "event": "done", "data": { "text": "${said.text}" } }] }
    });
    let fields = wf.as_object_mut().unwrap();
    fields.extend(more.as_object().unwrap().clone());
    wf
}

fn one(more: &Value) -> String {
    check(&[("workflows/answers/ask@1", route(more))])
}

fn steps(steps: &Value) -> String {
    one(&json!({ "steps": steps, "result": { "events": [] } }))
}

#[test]
fn a_route_streams_what_its_step_writes() {
    assert_eq!(one(&json!({})), "");
    let known = json!({ "response": { "headers": { "x-who": "${who.text}" }, "status": "${request.query.s}" } });
    assert_eq!(one(&known), "");
}

#[test]
fn the_piece_is_typed_and_read_only_there() {
    let said =
        steps(&json!([{ "name": "a", "node": "ai/ask@1", "stream": { "data": "${chunk.txt}" } }]));
    assert!(said.contains("txt"), "{said}");
    let said = steps(
        &json!([{ "name": "a", "node": "ai/ask@1", "inputs": { "q": "${chunk.text}" }, "stream": {} }]),
    );
    assert!(said.contains("chunk"), "{said}");
    let said = steps(
        &json!([{ "name": "a", "node": "ai/ask@1", "stream": { "if": "${chunk.nope} == 1" } }]),
    );
    assert!(said.contains("nope"), "{said}");
}

#[test]
fn a_node_that_writes_nothing_has_no_stream() {
    let said = steps(&json!([{ "name": "a", "node": "dev/plain@1", "stream": {} }]));
    assert!(said.contains("sends nothing while it works"), "{said}");
    let said = steps(&json!([{ "transaction": "save", "steps": [
        { "name": "a", "node": "ai/ask@1", "stream": {} }
    ] }]));
    assert!(said.contains("transaction"), "{said}");
}

#[test]
fn a_streamed_route_sends_something_and_answers_with_events() {
    let said = steps(&json!([{ "name": "a", "node": "ai/ask@1" }]));
    assert!(said.contains("no step sends anything"), "{said}");
    let said = one(&json!({ "result": { "text": "${said.text}" } }));
    assert!(said.contains("no \"events\""), "{said}");
    let said = one(&json!({ "response": { "page": "Ask" } }));
    assert!(said.contains("take \"page\" out"), "{said}");
    let late = json!({ "response": { "headers": { "x-text": "${said.text}" } } });
    assert!(one(&late).contains("leave with the first piece"));
    let http = json!({ "trigger": { "http": { "method": "POST", "path": "/ask", "stream": { "as": "ndjson" },
        "idempotency": { "required": true } } } });
    assert!(one(&http).contains("\"stream\" and \"idempotency\""));
}

#[test]
fn a_called_workflow_sends_its_own_steps_pieces() {
    let called = |stream: &Value, wait: bool| {
        let mut steps = vec![json!({ "name": "a", "node": "ai/ask@1" })];
        if !stream.is_null() {
            steps[0]["stream"] = stream.clone();
        }
        if wait {
            steps.push(json!({ "name": "w", "wait": { "for": "1m" } }));
        }
        let inner =
            json!({ "name": "ai/think", "steps": steps, "result": { "text": "${a.text}" } });
        let outer = route(&json!({ "steps": [
            { "name": "said", "node": "workflows/ai/think@1", "stream": { "data": "${chunk}" } }
        ] }));
        check(&[
            ("workflows/answers/ask@1", outer),
            ("workflows/ai/think@1", inner),
        ])
    };
    assert_eq!(called(&json!({}), false), "");
    assert!(called(&Value::Null, false).contains("sends nothing while it works"));
    assert!(called(&json!({}), true).contains("has a wait"));
}
