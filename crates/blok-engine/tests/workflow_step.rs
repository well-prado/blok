//! A workflow as a step of another (ADR 0034): its steps run in the caller's run, keyed under
//! the calling step; its result is checked against the step's `output`; its spans say which call
//! they belong to, so a trace nests them even when the same workflow is called twice.
#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use blok_domain::{BlokError, NodeContract, Span, UnitKind, Workflow};
use blok_engine::{CallOptions, EngineBuilder, NodeContext, NodeHandler, SpanSink};
use serde_json::{Value, json};

/// Returns its step key and its input's `n`.
struct Echo(NodeContract);

#[async_trait]
impl NodeHandler for Echo {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        Ok(json!({ "stepKey": ctx.step_key, "n": input["n"] }))
    }
}

#[derive(Default)]
struct Spans(Mutex<Vec<Span>>);

impl SpanSink for Spans {
    fn record(&self, span: Span) {
        self.0.lock().unwrap().push(span);
    }
}

fn echo() -> Arc<Echo> {
    Arc::new(Echo(
        serde_json::from_value(json!({
            "id": "t/echo@1",
            "input": { "type": "object" },
            "output": { "type": "object" }
        }))
        .unwrap(),
    ))
}

fn workflow(doc: Value) -> Workflow {
    serde_json::from_value(doc).unwrap()
}

/// `child` answers its `inner` step; `parent` calls it twice and once for each item.
fn engine(sink: Arc<Spans>, child_output: Option<Value>) -> blok_engine::Engine {
    let child = workflow(json!({
        "name": "child",
        "steps": [{ "name": "inner", "node": "t/echo@1", "inputs": { "n": "${request.body.n}" } }],
        "result": { "n": "${inner.n}", "stepKey": "${inner.stepKey}" }
    }));
    let mut first = json!({ "name": "a", "node": "workflows/child@1", "inputs": { "n": 1 } });
    if let Some(schema) = child_output {
        first["output"] = schema;
    }
    let parent = workflow(json!({
        "name": "parent",
        "steps": [
            first,
            { "name": "b", "node": "workflows/child@1", "inputs": { "n": 2 } },
            { "name": "fan", "node": "workflows/child@1", "each": "${request.body.items}",
              "inputs": { "n": "${item}" } }
        ],
        "result": { "a": "${a}", "b": "${b}", "fan": "${fan}" }
    }));
    EngineBuilder::new()
        .node(echo())
        .workflow("workflows/child@1", child)
        .workflow("workflows/parent@1", parent)
        .span_sink(sink)
        .build()
        .unwrap()
        .0
}

fn run(id: &str) -> CallOptions {
    CallOptions {
        run_id: Some(id.to_owned()),
        ..CallOptions::default()
    }
}

#[tokio::test]
async fn a_sub_workflows_steps_are_keyed_and_traced_under_the_calling_step() {
    let sink = Arc::new(Spans::default());
    let engine = engine(Arc::clone(&sink), None);
    let out = engine
        .call_with_options(
            "workflows/parent@1",
            json!({ "body": { "items": [7] } }),
            run("run_w"),
        )
        .await
        .unwrap();
    assert_eq!(out["a"], json!({ "n": 1, "stepKey": "a:inner" }));
    assert_eq!(out["b"]["stepKey"], "b:inner");
    assert_eq!(out["fan"], json!([{ "n": 7, "stepKey": "fan[0]:inner" }]));

    let spans = sink.0.lock().unwrap().clone();
    let at = |path: &str| {
        spans
            .iter()
            .find(|s| s.path.as_deref() == Some(path))
            .unwrap_or_else(|| panic!("no span at {path}: {spans:?}"))
    };
    for call in ["a", "b", "fan[0]"] {
        let sub = at(call);
        assert_eq!(sub.kind, UnitKind::Workflow);
        assert_eq!(sub.id, "workflows/child@1");
        assert_eq!(sub.within, None);
        let inner = at(&format!("{call}:inner"));
        assert_eq!(inner.kind, UnitKind::Node);
        assert_eq!(inner.within.as_deref(), Some(call), "{inner:?}");
    }
    let root = spans.iter().find(|s| s.parent.is_none()).unwrap();
    assert_eq!((root.path.as_deref(), root.within.as_deref()), (None, None));
}

#[tokio::test]
async fn a_sub_workflows_result_is_validated_against_the_steps_output() {
    let narrow = json!({
        "type": "object", "required": ["n"],
        "properties": { "n": { "type": "string" }, "stepKey": { "type": "string" } }
    });
    let engine = engine(Arc::new(Spans::default()), Some(narrow));
    let err = engine
        .call("workflows/parent@1", json!({ "body": { "items": [] } }))
        .await
        .unwrap_err();
    assert_eq!(err.code, "invalid_output", "{err:?}");
    assert_eq!(err.node, "workflows/child@1");
}
