//! The static checker reads a workflow's guards: an `if` (a step's or a `conditions` branch's)
//! narrows a nullable value it proves is there (BLOK-141, BLOK-145), lets a step read a step
//! skipped by the same or a weaker `if` (BLOK-151), and a step answers only for the errors it can
//! raise (BLOK-144).
#![allow(clippy::unwrap_used)]

use blok_domain::{NodeContract, NodeShape, Workflow, check_workflow};
use serde_json::{Value, json};

fn contract(raw: &Value) -> NodeContract {
    serde_json::from_value(raw.clone()).unwrap()
}

/// `t/give@1` answers `{id: string | null, n: integer}`; `t/take@1` needs `{id: string}`;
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
        "t/nest@1" => json!({
            "id": id,
            "input": { "type": "object" },
            "output": { "type": "object", "additionalProperties": false, "required": ["customer"],
                "properties": { "customer": { "type": ["object", "null"], "required": ["id"],
                    "additionalProperties": false, "properties": { "id": { "type": "string" } } } } }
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
    let wf: Workflow = serde_json::from_value(json!({
        "name": "guards",
        "trigger": { "http": { "method": "POST", "path": "/g", "errors": { "boom": 500 } } },
        "steps": steps,
        "result": { "ok": true }
    }))
    .unwrap();
    check_workflow(&wf, &lookup).problems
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
    for guard in [
        "${g.id} == null",
        "${g.id} != null || ${g.n} > 0",
        "${g.n} > 0",
    ] {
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
        found[0].contains("step \"u\"") && found[0].contains("may be null"),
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

/// A later branch knows every earlier condition failed: `else` after `== null` proves the value
/// is there (BLOK-180).
#[test]
fn an_else_knows_the_earlier_conditions_failed() {
    let u = json!({ "name": "u", "node": "t/take@1", "inputs": { "id": "${g.id}" } });
    let after_null = json!([give(), { "conditions": [
        { "if": "${g.id} == null", "steps": [] },
        { "else": [u.clone()] }
    ] }]);
    assert_eq!(problems(&after_null), Vec::<String>::new());
    let after_either = json!([give(), { "conditions": [
        { "if": "${g.n} > 1 || ${g.id} == null", "steps": [] },
        { "if": "${g.n} > 0", "steps": [u.clone()] }
    ] }]);
    assert_eq!(problems(&after_either), Vec::<String>::new());
    let after_other = json!([give(), { "conditions": [
        { "if": "${g.n} > 0", "steps": [] },
        { "else": [u] }
    ] }]);
    let found = problems(&after_other);
    assert!(found.iter().any(|p| p.contains("may be null")), "{found:?}");
}

/// A field read through an object that may be null may be null itself (BLOK-180).
#[test]
fn a_field_of_a_nullable_object_may_be_null() {
    let read = |guard: Option<&str>| {
        let mut step =
            json!({ "name": "t", "node": "t/take@1", "inputs": { "id": "${c.customer.id}" } });
        if let Some(guard) = guard {
            step["if"] = json!(guard);
        }
        problems(&json!([{ "name": "c", "node": "t/nest@1", "inputs": {} }, step]))
    };
    let found = read(None);
    assert!(found.iter().any(|p| p.contains("may be null")), "{found:?}");
    assert_eq!(read(Some("${c.customer} != null")), Vec::<String>::new());
    assert_eq!(read(Some("${c.customer.id} != null")), Vec::<String>::new());
}

/// CORE-28: one branch runs, so two of them may name a step alike, and each reads its own.
#[test]
fn exclusive_branches_may_use_the_same_step_names() {
    let same = json!([give(), { "conditions": [
        { "if": "${g.n} == 1", "steps": [
            { "name": "s", "node": "t/give@1", "if": "${g.n} == 5", "inputs": {} },
            { "name": "r", "node": "t/take@1", "if": "${s.n} != null", "inputs": { "id": "x" } }
        ] },
        { "if": "${g.n} == 2", "steps": [
            { "name": "s", "node": "t/nest@1", "inputs": {} },
            { "name": "r", "node": "t/take@1", "inputs": { "id": "x${s.customer}" } }
        ] },
        { "else": [{ "name": "s", "node": "t/give@1", "inputs": {} }] }
    ] }]);
    assert_eq!(problems(&same), Vec::<String>::new());

    // Not with a step outside the branches, before or after, nor twice in one branch.
    let branch = |steps: Value| json!({ "conditions": [{ "if": "${g.n} == 1", "steps": steps }] });
    let named = |name: &str| json!({ "name": name, "node": "t/give@1", "inputs": {} });
    for steps in [
        json!([give(), branch(json!([named("g")]))]),
        json!([give(), branch(json!([named("s")])), named("s")]),
        json!([give(), branch(json!([named("s"), named("s")]))]),
    ] {
        let found = problems(&steps);
        assert!(
            found.iter().any(|p| p.contains("Two steps are named")),
            "{found:?}"
        );
    }
}

#[test]
fn an_http_path_starts_with_a_slash() {
    let wf: Workflow = serde_json::from_value(json!({
        "name": "orders",
        "trigger": { "http": { "method": "GET", "path": "orders" } },
        "steps": [{ "name": "a", "node": "t/give@1" }],
        "result": { "ok": true }
    }))
    .unwrap();
    let problems = check_workflow(&wf, &lookup).problems;
    assert!(
        problems.iter().any(|p| p.contains("A path starts with")),
        "{problems:?}"
    );
}
