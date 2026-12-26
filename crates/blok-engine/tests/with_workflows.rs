//! `Engine::with_workflows` (BLOK-181): `blokctl dev` reloads an edited workflow without
//! rebuilding the engine. The edited workflow and its callers get a new plan, every other plan
//! stays the same, and the engine it came from keeps serving what it had (ADR 0022).
#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, NodeContract, Workflow};
use blok_engine::{Engine, EngineBuilder, NodeContext, NodeHandler};
use serde_json::{Value, json};

/// Answers its input's `word`.
struct Say(NodeContract);

#[async_trait]
impl NodeHandler for Say {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        Ok(json!({ "word": input["word"] }))
    }
}

fn say() -> Arc<Say> {
    Arc::new(Say(serde_json::from_value(json!({
        "id": "t/say@1",
        "input": { "type": "object", "properties": { "word": { "type": "string" } } },
        "output": { "type": "object", "additionalProperties": false,
            "properties": { "word": { "type": "string" } } }
    }))
    .unwrap()))
}

/// A workflow saying `word`, or calling `calls` and answering its word.
fn workflow(word: &str, calls: Option<&str>) -> Workflow {
    let steps = match calls {
        Some(id) => json!([{ "name": "s", "node": id, "inputs": {} }]),
        None => json!([{ "name": "s", "node": "t/say@1", "inputs": { "word": word } }]),
    };
    serde_json::from_value(
        json!({ "name": "w", "steps": steps, "result": { "word": "${s.word}" } }),
    )
    .unwrap()
}

/// `inner` says "one", `outer` calls it, `other` says "other".
fn workflows(inner: &str) -> Vec<(String, Workflow)> {
    vec![
        ("workflows/inner@1".to_owned(), workflow(inner, None)),
        (
            "workflows/outer@1".to_owned(),
            workflow("", Some("workflows/inner@1")),
        ),
        ("workflows/other@1".to_owned(), workflow("other", None)),
    ]
}

fn engine() -> (Engine, BTreeMap<String, blok_domain::WorkflowShape>) {
    let mut builder = EngineBuilder::new().node(say());
    for (id, wf) in workflows("one") {
        builder = builder.workflow(id, wf);
    }
    builder.build().unwrap()
}

async fn word(engine: &Engine, id: &str) -> Value {
    engine.call(id, json!({ "body": {} })).await.unwrap()["word"].clone()
}

fn ids(list: &[&str]) -> BTreeSet<String> {
    list.iter().map(|id| format!("workflows/{id}@1")).collect()
}

#[tokio::test]
async fn an_edited_sub_workflow_reaches_its_caller_and_leaves_the_others_as_they_were() {
    let (old, shapes) = engine();
    let (new, new_shapes) = old
        .with_workflows(workflows("two"), &ids(&["inner"]), &shapes)
        .unwrap();
    assert_eq!(word(&new, "workflows/inner@1").await, "two");
    assert_eq!(word(&new, "workflows/outer@1").await, "two");
    assert_eq!(word(&new, "workflows/other@1").await, "other");
    // The caller's plan holds the sub-workflow, so it changed; the other one did not.
    for id in ["workflows/inner@1", "workflows/outer@1"] {
        assert_ne!(new.plan_hash(id), old.plan_hash(id), "{id}");
    }
    let other = "workflows/other@1";
    assert_eq!(new.plan_hash(other), old.plan_hash(other));
    assert!(std::ptr::eq(
        &raw const *new_shapes[other],
        &raw const *shapes[other]
    ));
    // What was serving keeps serving its version: a run started there finishes on it.
    assert_eq!(word(&old, "workflows/outer@1").await, "one");

    // The same plans as an engine built from scratch on the edited workflows.
    let mut builder = EngineBuilder::new().node(say());
    for (id, wf) in workflows("two") {
        builder = builder.workflow(id, wf);
    }
    let (full, _) = builder.build().unwrap();
    for (id, _) in workflows("two") {
        assert_eq!(new.plan_hash(&id), full.plan_hash(&id), "{id}");
    }
}

#[tokio::test]
async fn a_removed_workflow_is_gone_and_a_caller_left_without_it_fails_the_check() {
    let (old, shapes) = engine();
    let mut without_other = workflows("one");
    without_other.pop();
    let (new, _) = old
        .with_workflows(without_other, &ids(&["other"]), &shapes)
        .unwrap();
    assert!(new.workflow("workflows/other@1").is_none());
    assert_eq!(word(&new, "workflows/outer@1").await, "one");

    let mut without_inner = workflows("one");
    without_inner.remove(0);
    let problems = old
        .with_workflows(without_inner, &ids(&["inner"]), &shapes)
        .unwrap_err();
    assert!(
        problems.iter().any(|p| p.starts_with("workflows/outer@1:")),
        "{problems:?}"
    );
}

/// A workflow may read one item of a list the caller sent (BLOK-467): it counts as sent when the
/// list has it, and as missing when it does not.
#[tokio::test]
async fn a_request_may_be_read_by_its_position_in_a_list() {
    let mut needs = Say(say().0.clone());
    needs.0.input.required = Some(vec!["word".to_owned()]);
    let wf = serde_json::from_value(json!({ "name": "w",
        "steps": [{ "name": "s", "node": "t/say@1", "inputs": { "word": "${request.body.items.0.word}" } }],
        "result": { "word": "${s.word}" } }))
    .unwrap();
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(needs))
        .workflow("workflows/first@1", wf)
        .build()
        .unwrap();
    let ask =
        |items: Value| engine.call("workflows/first@1", json!({ "body": { "items": items } }));
    assert_eq!(ask(json!([{ "word": "hi" }])).await.unwrap()["word"], "hi");
    let refused = ask(json!([])).await.unwrap_err();
    assert_eq!(refused.code, "invalid_input");
    assert!(
        refused.message.contains("body.items.0.word"),
        "{}",
        refused.message
    );
}
