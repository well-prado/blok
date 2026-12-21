//! A workflow as a step of another (ADR 0035): its steps run in the caller's run, keyed under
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

/// `d0` calls `d1`, which calls `d2`, ... down to `d<depth>`, which runs the echo node.
fn chain(depth: u32) -> Result<blok_engine::Engine, Vec<String>> {
    let mut builder = EngineBuilder::new().node(echo());
    for i in 0..=depth {
        let step = if i == depth {
            json!({ "name": "s", "node": "t/echo@1", "inputs": { "n": "${request.body.n}" } })
        } else {
            json!({ "name": "s", "node": format!("workflows/d{}@1", i + 1), "inputs": { "n": "${request.body.n}" } })
        };
        let wf = workflow(
            json!({ "name": format!("d{i}"), "steps": [step], "result": { "n": "${s.n}" } }),
        );
        builder = builder.workflow(format!("workflows/d{i}@1"), wf);
    }
    builder.build().map(|(engine, _)| engine)
}

/// BLOK-53: 40 nested calls overflowed a tokio worker's 2 MiB stack and aborted the process. The
/// deepest chain allowed runs; one more level is refused when the workflows load. On workers with
/// `blokctl`'s 8 MiB stack: an unoptimized build takes several times the stack per level that a
/// release build does (which ran 30 levels in 2 MiB).
#[test]
fn a_chain_of_sub_workflows_runs_to_its_limit_and_fails_past_it() {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_stack_size(8 << 20)
        .enable_all()
        .build()
        .unwrap()
        .block_on(chain_to_the_limit());
}

async fn chain_to_the_limit() {
    let max = blok_engine::MAX_WORKFLOW_DEPTH;
    let deepest = chain(max).unwrap();
    let out = tokio::spawn(async move {
        deepest
            .call("workflows/d0@1", json!({ "body": { "n": 7 } }))
            .await
    });
    assert_eq!(out.await.unwrap().unwrap()["n"], 7);

    // BLOK-172: one more level is refused before any run, naming the error a run would get.
    let problems = chain(max + 1).err().unwrap_or_default();
    assert!(
        problems.iter().any(|p| p.contains("workflow_too_deep")),
        "{problems:?}"
    );
}
