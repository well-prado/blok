//! BLOK-172: `check` refuses a chain of sub-workflow calls nested past the engine's limit, and
//! names only the workflow where the chain first goes past it.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use blok_domain::{MAX_NESTED_WORKFLOW_CALLS, Workflow, check_workflows};
use serde_json::json;

/// `w0` calls `w1`, which calls `w2`, … down to `w<calls>`, which runs no step of its own.
fn chain(calls: usize) -> Vec<(String, Workflow)> {
    (0..=calls)
        .map(|i| {
            let steps = if i == calls {
                json!([])
            } else {
                json!([{ "name": "next", "node": format!("workflows/w{}@1", i + 1) }])
            };
            let wf = json!({ "name": format!("w{i}"), "version": "1.0.0", "steps": steps });
            (
                format!("workflows/w{i}@1"),
                serde_json::from_value(wf).unwrap(),
            )
        })
        .collect()
}

fn too_deep(problems: &[String]) -> Vec<&String> {
    problems
        .iter()
        .filter(|p| p.contains("workflow_too_deep"))
        .collect()
}

#[test]
fn a_chain_at_the_limit_passes_and_one_past_it_is_named_once() {
    let (problems, _) = check_workflows(&chain(MAX_NESTED_WORKFLOW_CALLS), &BTreeMap::new());
    assert!(too_deep(&problems).is_empty(), "{problems:?}");

    let (problems, _) = check_workflows(&chain(MAX_NESTED_WORKFLOW_CALLS + 3), &BTreeMap::new());
    let found = too_deep(&problems);
    assert_eq!(found.len(), 1, "{problems:?}");
    assert!(found[0].starts_with("workflows/w2@1:"), "{found:?}");
}
