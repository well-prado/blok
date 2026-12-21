//! The static checker reads a workflow's guards: an `if` (a step's or a `conditions` branch's)
//! narrows a nullable value it proves is there (BLOK-141, BLOK-145), lets a step read a step
//! skipped by the same or a weaker `if` (BLOK-151), and a step answers only for the errors it can
//! raise (BLOK-144). An `else` (or a later `if`) knows every earlier `if` failed, and a field
//! read through a value that may be null may be null too (BLOK-180).
#![allow(clippy::unwrap_used)]

use blok_domain::{NodeContract, NodeShape, Workflow, check_workflow};
use serde_json::{Value, json};

fn contract(raw: &Value) -> NodeContract {
    serde_json::from_value(raw.clone()).unwrap()
}

/// `t/give@1` answers `{id: string | null, n: integer}`; `t/take@1` needs `{id: string}`;
/// `t/deep@1` answers `{user: {id: string} | null}`;
/// `t/tz@1` fails with `unknown_timezone` only when given `timezone`.
fn lookup(id: &str) -> Option<NodeShape> {
    let raw = match id {
        "t/give@1" => json!({
            "id": id,
            "input": { "type": "object" },
            "output": { "type": "object", "additionalProperties": false, "required": ["id", "n"],
                "properties": { "id": { "type": ["string", "null"] }, "n": { "type": "integer" } } }
        }),
        "t/take@1" => json!({
            "id": id,
            "input": { "type": "object", "additionalProperties": false, "required": ["id"],
                "properties": { "id": { "type": "string" } } },
            "output": { "type": "object", "additionalProperties": false, "properties": {} }
        }),
        "t/deep@1" => json!({
            "id": id,
            "input": { "type": "object" },
            "output": { "type": "object", "additionalProperties": false, "required": ["user"],
                "properties": { "user": { "type": ["object", "null"], "additionalProperties": false,
                    "required": ["id"], "properties": { "id": { "type": "string" } } } } }
        }),
        "t/tz@1" => json!({
            "id": id,
            "input": { "type": "object", "additionalProperties": false,
                "properties": { "timezone": { "type": "string" } } },
            "output": { "type": "object", "additionalProperties": false, "properties": {} },
            "errors": ["unknown_timezone", "boom"],
            "errorInputs": { "unknown_timezone": ["timezone"] }
        }),
        _ => return None,
    };
    Some(NodeShape::from(&contract(&raw)))
}

fn problems(steps: &Value) -> Vec<String> {
    answer(steps, &json!({ "ok": true })).problems
}

fn answer(steps: &Value, result: &Value) -> blok_domain::CheckResult {
    let wf: Workflow = serde_json::from_value(json!({
        "name": "guards",
        "trigger": { "http": { "method": "POST", "path": "/g", "errors": { "boom": 500 } } },
        "steps": steps,
        "result": result
    }))
    .unwrap();
    check_workflow(&wf, &lookup)
}

fn give() -> Value {
    json!({ "name": "g", "node": "t/give@1", "inputs": {} })
}

fn take(guard: Option<&str>) -> Value {
    let mut step = json!({ "name": "t", "node": "t/take@1", "inputs": { "id": "${g.id}" } });
    if let Some(guard) = guard {
        step["if"] = json!(guard);
    }
    step
}

#[test]
fn a_step_if_narrows_what_it_proves_is_there() {
    let unguarded = problems(&json!([give(), take(None)]));
    assert!(
        unguarded.iter().any(|p| p.contains("may be null")),
        "{unguarded:?}"
    );
    for guard in [
        "${g.id} != null",
        "${g.id} == 'x'",
        "!(${g.id} == null)",
        "${g.n} > 0 && ${g.id} != null",
        "(${g.id} != null && ${g.n} > 0) || (${g.id} != null && ${g.n} < 0)",
    ] {
        let found = problems(&json!([give(), take(Some(guard))]));
        assert!(found.is_empty(), "{guard}: {found:?}");
    }
    let null = problems(&json!([give(), take(Some("${g.id} == null"))]));
    assert!(
        null.len() == 1 && null[0].contains("but ${g.id} is null"),
        "{null:?}"
    );
    for guard in ["${g.id} != null || ${g.n} > 0", "${g.n} > 0"] {
        let found = problems(&json!([give(), take(Some(guard))]));
        assert!(
            found.iter().any(|p| p.contains("may be null")),
            "{guard}: {found:?}"
        );
    }
}

#[test]
fn a_conditions_branch_narrows_like_an_if() {
    let branches = json!([give(), { "conditions": [
        { "if": "${g.id} != null", "steps": [take(None)] },
        { "else": [{ "name": "u", "node": "t/take@1", "inputs": { "id": "${g.id}" } }] }
    ] }]);
    let found = problems(&branches);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].contains("step \"u\"") && found[0].contains("is null"),
        "{found:?}"
    );
}

#[test]
fn a_step_reads_a_skipped_step_only_under_the_same_or_a_stronger_if() {
    let skipped =
        json!({ "name": "s", "node": "t/give@1", "if": "${request.body.more}", "inputs": {} });
    let reader = |name: &str, guard: Option<&str>| {
        let mut step = json!({ "name": name, "node": "t/take@1", "inputs": { "id": "x${s.n}" } });
        if let Some(guard) = guard {
            step["if"] = json!(guard);
        }
        step
    };
    for guard in [
        "${request.body.more}",
        "${request.body.more} && ${request.body.other} == 1",
        "${s.n} != null",
        "${s.n} != null && ${s.n} > 2",
    ] {
        let found = problems(&json!([skipped, reader("r", Some(guard))]));
        assert!(found.is_empty(), "{guard}: {found:?}");
    }
    let in_branch = json!([skipped, { "conditions": [
        { "if": "${request.body.more}", "steps": [reader("r", None)] }
    ] }]);
    assert_eq!(problems(&in_branch), Vec::<String>::new());
    for guard in [
        None,
        Some("${request.body.other} == 1"),
        Some("${request.body.more} || ${request.body.other} == 1"),
        Some("${s.n} > 2"),
    ] {
        let found = problems(&json!([skipped, reader("r", guard)]));
        assert!(
            found
                .iter()
                .any(|p| p.contains("reads step \"s\"") && p.contains("\"if\"")),
            "{guard:?}: {found:?}"
        );
    }
}

#[test]
fn a_step_answers_only_for_errors_its_inputs_can_raise() {
    let tz = |inputs: Value| json!([{ "name": "now", "node": "t/tz@1", "inputs": inputs }]);
    assert_eq!(problems(&tz(json!({}))), Vec::<String>::new());
    let given = problems(&tz(json!({ "timezone": "America/Sao_Paulo" })));
    assert!(
        given.len() == 1 && given[0].contains("\"unknown_timezone\""),
        "{given:?}"
    );
}

fn reader(name: &str, from: &str) -> Value {
    json!({ "name": name, "node": "t/take@1", "inputs": { "id": from } })
}

#[test]
fn an_else_knows_every_earlier_if_failed() {
    let chain = |first: &str| {
        json!([give(), { "conditions": [
            { "if": first, "steps": [reader("a", "x")] },
            { "if": "${g.n} > 0", "steps": [reader("b", "${g.id}")] },
            { "else": [reader("c", "${g.id}")] }
        ] }])
    };
    for first in [
        "${g.id} == null",
        "!(${g.id} != null)",
        "${g.id} == null || ${g.n} == 3",
    ] {
        let found = problems(&chain(first));
        assert!(found.is_empty(), "{first}: {found:?}");
    }
    for first in ["${g.id} != 'x'", "${g.id} == null && ${g.n} == 3"] {
        let found = problems(&chain(first));
        assert!(
            found.len() == 2 && found.iter().all(|p| p.contains("may be null")),
            "{first}: {found:?}"
        );
    }
    let known_null = problems(&json!([give(), { "conditions": [
        { "if": "${g.id} != null", "steps": [reader("a", "${g.id}")] },
        { "else": [reader("b", "${g.id}")] }
    ] }]));
    assert!(
        known_null.len() == 1
            && known_null[0].contains("step \"b\"")
            && known_null[0].contains("is null"),
        "{known_null:?}"
    );
}

#[test]
fn a_field_of_a_value_that_may_be_null_may_be_null() {
    let deep = json!({ "name": "d", "node": "t/deep@1", "inputs": {} });
    let unguarded = problems(&json!([deep, reader("t", "${d.user.id}")]));
    assert!(
        unguarded.len() == 1 && unguarded[0].contains("may be null"),
        "{unguarded:?}"
    );
    for guard in [
        "${d.user} != null",
        "${d.user.id} != null",
        "${d.user.id} == 'x'",
    ] {
        let mut step = reader("t", "${d.user.id}");
        step["if"] = json!(guard);
        let found = problems(&json!([deep, step]));
        assert!(found.is_empty(), "{guard}: {found:?}");
    }
    let in_else = problems(&json!([deep, { "conditions": [
        { "if": "${d.user} == null", "steps": [reader("a", "x")] },
        { "else": [reader("b", "${d.user.id}")] }
    ] }]));
    assert_eq!(in_else, Vec::<String>::new());

    let skipped =
        json!({ "name": "s", "node": "t/give@1", "if": "${request.body.more}", "inputs": {} });
    let checked = answer(&json!([skipped]), &json!({ "n": "${s.n}" }));
    assert_eq!(checked.problems, Vec::<String>::new());
    let returns = serde_json::to_value(checked.returns.unwrap()).unwrap();
    assert_eq!(
        returns["properties"]["n"]["type"],
        json!(["integer", "null"])
    );
    let ran = answer(&json!([give()]), &json!({ "n": "${g.n}" }));
    let returns = serde_json::to_value(ran.returns.unwrap()).unwrap();
    assert_eq!(returns["properties"]["n"]["type"], json!("integer"));
}
