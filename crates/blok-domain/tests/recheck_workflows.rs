//! `recheck_workflows` (BLOK-181): after an edit, only the edited workflows and the ones that call
//! them are checked again; every other one keeps the shape it was checked into, and the answer
//! is the one `check_workflows` gives on the whole project.
#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};

use blok_domain::{NodeContract, NodeShape, Workflow, check_workflows, recheck_workflows};
use serde_json::{Value, json};

/// `t/echo@1` takes `{name: string}` and answers `{greeting: string}`.
fn echo() -> NodeContract {
    serde_json::from_value(json!({
        "id": "t/echo@1",
        "input": { "type": "object", "required": ["name"],
            "properties": { "name": { "type": "string" } } },
        "output": { "type": "object", "additionalProperties": false, "required": ["greeting"],
            "properties": { "greeting": { "type": "string" } } }
    }))
    .unwrap()
}

fn workflow(path: &str, steps: &Value, result: &Value) -> Workflow {
    serde_json::from_value(json!({
        "name": "w", "version": "1.0.0",
        "trigger": { "http": { "method": "POST", "path": path } },
        "steps": steps,
        "result": result
    }))
    .unwrap()
}

/// `inner` says hello, `outer` calls `inner`, `top` calls `outer`, and `lone` calls nothing.
fn project() -> Vec<(String, Workflow)> {
    let say = json!([{ "name": "say", "node": "t/echo@1", "inputs": { "name": "x" } }]);
    vec![
        (
            "inner".to_owned(),
            workflow("/inner", &say, &json!({ "greeting": "${say.greeting}" })),
        ),
        (
            "outer".to_owned(),
            workflow(
                "/outer",
                &json!([{ "name": "in", "node": "inner", "inputs": {} }]),
                &json!({ "greeting": "${in.greeting}" }),
            ),
        ),
        (
            "top".to_owned(),
            workflow(
                "/top",
                &json!([{ "name": "out", "node": "outer", "inputs": {} }]),
                &json!({ "greeting": "${out.greeting}" }),
            ),
        ),
        (
            "lone".to_owned(),
            workflow("/lone", &say, &json!({ "greeting": "${say.greeting}" })),
        ),
    ]
}

fn set(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

#[test]
fn an_edit_rechecks_the_workflow_and_its_callers_and_keeps_the_other_shapes() {
    let contracts = BTreeMap::from([("t/echo@1".to_owned(), echo())]);
    let node = |id: &str| contracts.get(id).map(NodeShape::from);
    let mut workflows = project();
    let (problems, before) = check_workflows(&workflows, &contracts);
    assert!(problems.is_empty(), "{problems:?}");

    let say = json!([{ "name": "say", "node": "t/echo@1", "inputs": { "name": "x" } }]);
    let result = json!({ "greeting": "${say.greeting}", "said": "${say.greeting}" });
    workflows[0].1 = workflow("/inner", &say, &result);
    let after = recheck_workflows(&workflows, &node, &set(&["inner"]), &before);
    assert!(after.problems.is_empty(), "{:?}", after.problems);
    assert_eq!(after.rechecked, set(&["inner", "outer", "top"]));
    // `lone` was not checked again: its shape is the very one checked before.
    assert!(std::ptr::eq(
        &raw const *after.shapes["lone"],
        &raw const *before["lone"]
    ));
    // The callers see the new answer, as a full check does.
    let (_, full) = check_workflows(&workflows, &contracts);
    assert_eq!(after.shapes, full);
    assert_ne!(after.shapes["inner"], before["inner"]);
}

#[test]
fn a_removed_sub_workflow_fails_its_callers() {
    let contracts = BTreeMap::from([("t/echo@1".to_owned(), echo())]);
    let node = |id: &str| contracts.get(id).map(NodeShape::from);
    let mut workflows = project();
    let (_, before) = check_workflows(&workflows, &contracts);
    workflows.remove(0);
    let after = recheck_workflows(&workflows, &node, &set(&["inner"]), &before);
    assert_eq!(after.rechecked, set(&["outer", "top"]));
    assert!(
        after
            .problems
            .iter()
            .any(|p| p.workflow.as_deref() == Some("outer")),
        "{:?}",
        after.problems
    );
    assert!(!after.shapes.contains_key("inner"));
}

#[test]
fn route_conflicts_and_circles_are_found_across_every_workflow() {
    let contracts = BTreeMap::from([("t/echo@1".to_owned(), echo())]);
    let node = |id: &str| contracts.get(id).map(NodeShape::from);
    let mut workflows = project();
    let (_, before) = check_workflows(&workflows, &contracts);

    // `lone` takes `/inner`, the route of a workflow that was not edited.
    let say = json!([{ "name": "say", "node": "t/echo@1", "inputs": { "name": "x" } }]);
    workflows[3].1 = workflow("/inner", &say, &json!({}));
    let after = recheck_workflows(&workflows, &node, &set(&["lone"]), &before);
    assert_eq!(after.rechecked, set(&["lone"]));
    assert!(
        after
            .problems
            .iter()
            .any(|p| p.to_string().contains("both answer POST /inner")),
        "{:?}",
        after.problems
    );

    // `inner` now calls `top`, which calls it through `outer`.
    let mut workflows = project();
    workflows[0].1 = workflow(
        "/inner",
        &json!([{ "name": "t", "node": "top", "inputs": {} }]),
        &json!({}),
    );
    let after = recheck_workflows(&workflows, &node, &set(&["inner"]), &before);
    assert!(
        after
            .problems
            .iter()
            .any(|p| p.to_string().contains("call each other in a circle")),
        "{:?}",
        after.problems
    );
}
