//! Each problem of the checker says where it is (BLOK-443): the workflow, the entry's JSON pointer,
//! the step and the field, with a code and what to do.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use blok_domain::{NodeContract, Problem, Workflow, find_problems, verify_workflows};
use serde_json::{Value, json};

const ID: &str = "workflows/orders/create@1";

fn contracts() -> BTreeMap<String, NodeContract> {
    let send = json!({
        "id": "mail/send@1",
        "input": { "type": "object", "properties": {
            "to": { "type": "string" },
            "lines": { "type": "array", "items": { "type": "object",
                "properties": { "cents": { "type": "integer" } }, "additionalProperties": false } }
        }, "required": ["to"], "additionalProperties": false },
        "output": { "type": "object", "properties": { "id": { "type": "string" } },
            "additionalProperties": false },
        "errors": ["refused"], "effects": ["email"],
    });
    let contract: NodeContract = serde_json::from_value(send).unwrap();
    BTreeMap::from([(contract.id.clone(), contract)])
}

fn workflow(steps: &Value) -> Vec<(String, Workflow)> {
    let whole = json!({ "name": "orders/create", "steps": steps, "result": {},
        "trigger": { "http": { "method": "POST", "path": "/orders", "errors": { "refused": 502 } } } });
    vec![(ID.to_owned(), serde_json::from_value(whole).unwrap())]
}

fn problems(steps: &Value) -> Vec<Problem> {
    find_problems(&workflow(steps), &contracts()).0
}

/// The only problem: its code, pointer, step and field.
fn place(steps: &Value) -> [String; 4] {
    let found = problems(steps);
    assert_eq!(found.len(), 1, "{found:#?}");
    let one = &found[0];
    assert_eq!(one.workflow.as_deref(), Some(ID));
    assert!(
        !one.suggestion.is_empty() && !one.message.contains(ID),
        "{one:?}"
    );
    let or_none = |text: &Option<String>| text.clone().unwrap_or_default();
    let (at, step, field) = (or_none(&one.at), or_none(&one.step), or_none(&one.field));
    [one.code.to_owned(), at, step, field]
}

fn send(name: &str, inputs: &Value) -> Value {
    json!({ "name": name, "node": "mail/send@1", "inputs": inputs })
}

#[test]
fn a_problem_of_a_step_has_its_pointer_and_field() {
    let good = || send("first", &json!({ "to": "a@b.c" }));
    assert_eq!(
        place(&json!([good(), send("second", &json!({ "to": 3 }))])),
        ["wrong-type", "/steps/1", "second", "inputs.to"]
    );
    let line = json!({ "to": "a@b.c", "lines": [{ "cents": 1 }, { "cents": "x" }] });
    assert_eq!(
        place(&json!([send("second", &line)])),
        ["wrong-type", "/steps/0", "second", "inputs.lines[1].cents"]
    );
    assert_eq!(
        place(&json!([send("second", &json!({}))])),
        ["missing-field", "/steps/0", "second", "inputs.to"]
    );
    let unknown = json!({ "name": "second", "node": "mail/sned@1", "inputs": {} });
    assert_eq!(
        place(&json!([good(), unknown])),
        ["unknown-node", "/steps/1", "second", "node"]
    );
    assert_eq!(
        place(&json!([good(), good()])),
        ["duplicate-name", "/steps/1", "first", "name"]
    );
}

#[test]
fn a_nested_entry_has_the_whole_way_to_it() {
    let bad = || send("inner", &json!({ "to": "${nowhere.x}" }));
    let code = |at: &str| ["unknown-reference", at, "inner", "inputs.to"].map(str::to_owned);
    let branches = json!([{ "conditions": [
        { "if": "${request.body.a} == true", "steps": [] }, { "else": [bad()] } ] }]);
    assert_eq!(place(&branches), code("/steps/0/conditions/1/else/0"));
    let parallel = json!([{ "parallel": [send("one", &json!({ "to": "a" })), bad()] }]);
    assert_eq!(place(&parallel), code("/steps/0/parallel/1"));
    let mut outer = send("outer", &json!({ "to": "a" }));
    outer["onError"] = json!([bad()]);
    assert_eq!(place(&json!([outer])), code("/steps/0/onError/0"));
    // A `fail` has no name of its own: the step it is inside.
    let mut outer = send("outer", &json!({ "to": "a" }));
    outer["undo"] = json!([{ "fail": "refused", "if": "${nowhere.x} == 1" }]);
    assert_eq!(
        place(&json!([outer])),
        ["unknown-reference", "/steps/0/undo/0", "outer", "if"]
    );
}

#[test]
fn a_problem_of_no_step_is_of_the_workflow() {
    let mut two = workflow(&json!([send("a", &json!({ "to": "a" }))]));
    let other = "workflows/orders/again@1".to_owned();
    two.push((other.clone(), two[0].1.clone()));
    let (found, _) = find_problems(&two, &contracts());
    assert_eq!(found.len(), 1, "{found:#?}");
    assert_eq!(found[0].code, "already-taken");
    assert_eq!(found[0].workflow, Some(other));
    assert_eq!(found[0].field.as_deref(), Some("trigger.http.path"));
    assert_eq!(found[0].at, None);
    assert_eq!(found[0].suggestion, "A route belongs to one workflow.");

    // The caller of a workflow that wants more of the request is told at the step that calls it.
    let mut two = workflow(&json!([{ "name": "call", "node": "workflows/inner@1", "inputs": {} }]));
    let inner = json!({ "name": "inner",
        "steps": [send("a", &json!({ "to": "${request.query.to}" }))] });
    two.push((
        "workflows/inner@1".to_owned(),
        serde_json::from_value(inner).unwrap(),
    ));
    let (found, _) = find_problems(&two, &contracts());
    let asked = found
        .iter()
        .find(|p| p.code == "request-not-given")
        .unwrap();
    assert_eq!(asked.at.as_deref(), Some("/steps/0"));
    assert_eq!(asked.step.as_deref(), Some("call"));
}

#[test]
fn a_finding_of_the_verifier_is_a_warning_at_its_step() {
    let set = workflow(&json!([
        send("first", &json!({ "to": "a" })),
        send("second", &json!({ "to": "b" })),
    ]));
    let found = verify_workflows(&set, &contracts());
    let found: Vec<Problem> = found.iter().map(|f| f.problem(&set)).collect();
    assert_eq!(found.len(), 1, "{found:#?}");
    assert_eq!((found[0].code, found[0].is_error()), ("no-undo", false));
    assert_eq!(found[0].at.as_deref(), Some("/steps/0"));
    assert_eq!(found[0].step.as_deref(), Some("first"));
}
