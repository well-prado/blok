//! `ctx.write` (ADR 0071): what a node writes while it works, and what its caller gets of it.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use blok_domain::{BlokError, NodeContract, Workflow};
use blok_engine::{CallOptions, Engine, EngineBuilder, NodeContext, NodeHandler, StreamOut};
use serde_json::{Value, json};

/// Writes each piece of its input, then ends as `then` says: `ok`, `down` or `hang`.
struct Talker(NodeContract, Arc<AtomicU32>);

#[async_trait]
impl NodeHandler for Talker {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        self.1.fetch_add(1, Ordering::SeqCst);
        for piece in input["say"].as_array().unwrap() {
            if let Some(writer) = &ctx.write {
                // What the handler makes of a refusal is its business: the step fails all the same.
                let _ = writer.write(piece.clone()).await;
            }
        }
        match input["then"].as_str() {
            Some("down") => Err(BlokError::unexpected("down", "ai/talk@1")),
            Some("hang") => std::future::pending().await,
            _ => Ok(json!({ "heard": ctx.write.is_some() })),
        }
    }
}

fn engine(workflows: &[(&str, Value)]) -> (Arc<Engine>, Arc<AtomicU32>) {
    let contract = json!({
        "id": "ai/talk@1", "input": { "type": "object" }, "output": { "type": "object" },
        "idempotent": true, "retries": 2,
        "writes": { "type": "object", "additionalProperties": false, "required": ["text"],
            "properties": { "text": { "type": "string" } } }
    });
    let calls = Arc::new(AtomicU32::new(0));
    let talker = Talker(
        serde_json::from_value(contract).unwrap(),
        Arc::clone(&calls),
    );
    let mut builder = EngineBuilder::new().node(Arc::new(talker));
    for (id, wf) in workflows {
        let wf: Workflow = serde_json::from_value(wf.clone()).unwrap();
        builder = builder.workflow(*id, wf);
    }
    (Arc::new(builder.build().unwrap().0), calls)
}

fn talk(stream: &Value, inputs: &Value) -> Value {
    let mut step = json!({ "name": "said", "node": "ai/talk@1", "inputs": inputs });
    if !stream.is_null() {
        step["stream"] = stream.clone();
    }
    json!({ "name": "talk", "version": "1.0.0", "steps": [step], "result": { "heard": "${said.heard}" } })
}

async fn run(engine: &Engine, id: &str) -> (Result<Value, BlokError>, Vec<Value>) {
    let (out, mut pieces) = StreamOut::new();
    let options = CallOptions {
        stream: Some(out),
        ..CallOptions::default()
    };
    let call = engine.call_with_options(id, json!({ "body": { "who": "Ana" } }), options);
    let heard = async {
        let mut all = Vec::new();
        while let Some(piece) = pieces.next().await {
            all.push(piece);
        }
        all
    };
    tokio::join!(call, heard)
}

#[tokio::test]
async fn a_step_shapes_each_piece_and_keeps_some_back() {
    let stream = json!({ "data": { "t": "${chunk.text}", "to": "${request.body.who}" }, "event": "delta", "if": "${chunk.text} != \"-\"" });
    let say = json!({ "say": [{ "text": "a" }, { "text": "-" }, { "text": "b" }] });
    let (engine, _) = engine(&[("talk@1", talk(&stream, &say))]);
    let (ended, pieces) = run(&engine, "talk@1").await;
    assert_eq!(ended.unwrap(), json!({ "heard": true }));
    let one = |t: &str| json!({ "data": { "t": t, "to": "Ana" }, "event": "delta" });
    assert_eq!(pieces, [one("a"), one("b")]);
}

#[tokio::test]
async fn nobody_hears_a_step_without_a_stream_or_a_run_nobody_waits_for() {
    let say = json!({ "say": [{ "text": "a" }] });
    let (engine, _) = engine(&[
        ("quiet@1", talk(&Value::Null, &say)),
        ("talk@1", talk(&json!({}), &say)),
    ]);
    let (ended, pieces) = run(&engine, "quiet@1").await;
    assert_eq!(
        (ended.unwrap(), pieces.len()),
        (json!({ "heard": false }), 0)
    );
    let alone = engine.call("talk@1", json!({})).await.unwrap();
    assert_eq!(alone, json!({ "heard": false }));
}

#[tokio::test]
async fn a_called_workflows_events_are_the_callers_pieces() {
    let say = json!({ "say": [{ "text": "a" }] });
    let mut outer = talk(&json!({ "data": { "said": "${chunk}" }, "id": "1" }), &say);
    outer["steps"][0]["node"] = json!("inner@1");
    outer["steps"][0]["inputs"] = json!({});
    let (engine, _) = engine(&[
        ("inner@1", talk(&json!({ "data": "${chunk.text}" }), &say)),
        ("outer@1", outer),
    ]);
    let (ended, pieces) = run(&engine, "outer@1").await;
    assert_eq!(ended.unwrap(), json!({ "heard": true }));
    assert_eq!(pieces, [json!({ "data": { "said": "a" }, "id": "1" })]);
}

#[tokio::test]
async fn a_step_that_failed_after_a_piece_is_never_run_again() {
    let say = json!({ "say": [{ "text": "a" }], "then": "down" });
    let (engine, calls) = engine(&[("talk@1", talk(&json!({}), &say))]);
    let (ended, pieces) = run(&engine, "talk@1").await;
    assert_eq!(ended.unwrap_err().code, "unexpected");
    assert_eq!((pieces.len(), calls.load(Ordering::SeqCst)), (1, 1));
    // Before any piece, a passing failure is tried again as ever.
    let silent = json!({ "say": [], "then": "down" });
    let (engine, calls) = self::engine(&[("talk@1", talk(&json!({}), &silent))]);
    run(&engine, "talk@1").await.0.unwrap_err();
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_piece_that_does_not_fit_fails_the_step() {
    let say = json!({ "say": [{ "txt": "a" }] });
    let (engine, _) = engine(&[("talk@1", talk(&json!({}), &say))]);
    let (ended, pieces) = run(&engine, "talk@1").await;
    let err = ended.unwrap_err();
    assert_eq!(err.code, "invalid_output", "{}", err.message);
    assert!(err.message.contains("writes"), "{}", err.message);
    assert_eq!(pieces, Vec::<Value>::new());
}

#[tokio::test]
async fn the_step_is_cancelled_when_its_caller_leaves() {
    let say = json!({ "say": [{ "text": "a" }], "then": "hang" });
    let (engine, _) = engine(&[("talk@1", talk(&json!({}), &say))]);
    let (out, mut pieces) = StreamOut::new();
    let options = CallOptions {
        stream: Some(out),
        ..CallOptions::default()
    };
    let call =
        tokio::spawn(async move { engine.call_with_options("talk@1", json!({}), options).await });
    assert_eq!(
        pieces.next().await,
        Some(json!({ "data": { "text": "a" } }))
    );
    drop(pieces);
    let ended = tokio::time::timeout(Duration::from_secs(5), call).await;
    let err = ended.unwrap().unwrap().unwrap_err();
    assert_eq!((err.code.as_str(), err.retryable), ("client_closed", false));
}
