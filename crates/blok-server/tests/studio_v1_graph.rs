//! `GET /__blok/api/v1/workflows/*id` and `/map` (ADR 0073): the blocks of a workflow under the
//! same step paths its runs have, and what ties the workflows of an app together.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::Request;
use blok_domain::{BlokError, JsonSchema, NodeContract, Workflow};
use blok_engine::{
    CallOptions, Engine, EngineBuilder, NodeContext, NodeHandler, RunJournal, TraceStore,
};
use blok_server::BlokServerBuilder;
use blok_server::studio_api::WorkflowSource;
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};
use tower::ServiceExt;

const ROOT: &str = "workflows/orders/create@1";

fn map(name: &str) -> Value {
    json!({ "name": name, "node": "data/map@1", "inputs": { "v": 1 } })
}

fn workflows() -> Vec<(String, Workflow)> {
    let mut paid = map("paid");
    paid["undo"] = json!([map("refund")]);
    paid["onError"] = json!([map("tell")]);
    let errors =
        json!({ "nope": 409, "child_failed": 500, "invalid_input": 500, "run_key_busy": 409 });
    let http = json!({ "method": "POST", "path": "/orders", "errors": errors });
    let send = |name: &str, node: &str, inputs: Value| json!({ "name": name, "node": node, "inputs": inputs, "if": "${request.body.send} == true" });
    let root = json!([
        paid,
        { "conditions": [
            { "if": "${request.body.send} == false", "steps": [map("yes")] },
            { "else": [map("no"), { "fail": "nope" }] }
        ] },
        { "parallel": [map("a"), { "conditions": [{ "if": "${request.body.send} == false", "steps": [map("b")] }] }] },
        { "name": "ship", "node": "workflows/orders/ship@1" },
        { "wait": { "for": "0ms" } },
        send("mail", "queue/enqueue@1", json!({ "queue": "emails", "payload": {} })),
        send("lost", "queue/enqueue@1", json!({ "queue": "nobody", "payload": {} })),
        send("any", "queue/enqueue@1", json!({ "queue": "${request.body.queue}", "payload": {} })),
        send("told", "realtime/publish@1", json!({ "channel": "order:${request.body.id}" })),
        send("later", "run/start@1", json!({ "workflow": "workflows/orders/ship@1" }))
    ]);
    let live = json!({ "method": "GET", "path": "/live/:id", "live": { "on": ["order:${request.params.id}"] } });
    [
        (ROOT, json!({ "http": http }), root),
        ("workflows/orders/ship@1", Value::Null, json!([map("box")])),
        (
            "workflows/alerts/tell@1",
            json!({ "runs": { "on": ["deadline_missed"], "workflows": ["mail/*", "alerts/*"] } }),
            json!([map("box")]),
        ),
        (
            "workflows/mail/send@1",
            json!({ "queue": { "name": "emails" } }),
            json!([map("one")]),
        ),
        (
            "workflows/orders/live@1",
            json!({ "http": live }),
            json!([map("look")]),
        ),
    ]
    .into_iter()
    .map(|(id, trigger, steps)| {
        let mut wf = json!({ "name": id, "steps": steps, "result": {} });
        if id.contains("live") {
            wf["result"] = json!({ "events": [] });
        }
        if !trigger.is_null() {
            wf["trigger"] = trigger;
        }
        (id.to_owned(), serde_json::from_value(wf).unwrap())
    })
    .collect()
}

/// Stands for a system node this engine has no database for.
struct Sent(NodeContract);

#[async_trait]
impl NodeHandler for Sent {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, _: Value, _: &NodeContext) -> Result<Value, BlokError> {
        Ok(json!({}))
    }
}

fn app(added: usize) -> (Router, Arc<Engine>) {
    let store = Arc::new(MemoryStore::new());
    let mut builder = EngineBuilder::new()
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>);
    for id in ["queue/enqueue@1", "realtime/publish@1"] {
        let open = JsonSchema::default;
        builder = builder.node(Arc::new(Sent(NodeContract::new(id, open(), open()))));
    }
    for (id, wf) in workflows() {
        builder = builder.workflow(&id, wf);
    }
    let (engine, shapes) = builder.build().unwrap();
    let engine = Arc::new(engine);
    let source = WorkflowSource {
        file: "workflows/v1/orders/create/create.json".into(),
        language: "json",
        hash: "sha256:00".into(),
        lines: [("/steps/0", (5, 9)), ("/steps/0/undo/0", (7, 7))]
            .map(|(at, lines)| (at.to_owned(), lines))
            .into(),
        added,
    };
    let app = BlokServerBuilder::new(Arc::clone(&engine), workflows(), shapes)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>)
        .workflow_sources(BTreeMap::from([(ROOT.to_owned(), source)]))
        .build()
        .unwrap()
        .into_router();
    (app, engine)
}

async fn get(app: &Router, path: &str) -> (u16, Value) {
    let req = Request::get(format!("/__blok/api/v1{path}"));
    let answer = app.clone().oneshot(req.body(Body::empty()).unwrap()).await;
    let answer = answer.unwrap();
    let status = answer.status().as_u16();
    let body = axum::body::to_bytes(answer.into_body(), usize::MAX).await;
    (status, serde_json::from_slice(&body.unwrap()).unwrap())
}

/// Every block, wherever it is.
fn blocks(value: &Value, out: &mut Vec<Value>) {
    match value {
        Value::Object(map) => {
            if map.contains_key("kind") {
                out.push(value.clone());
            }
            map.values().for_each(|inner| blocks(inner, out));
        }
        Value::Array(items) => items.iter().for_each(|inner| blocks(inner, out)),
        _ => {}
    }
}

#[tokio::test]
async fn a_block_has_the_path_its_runs_give_it() {
    let (app, engine) = app(0);
    let (status, graph) = get(&app, &format!("/workflows/{ROOT}")).await;
    assert_eq!(status, 200, "{graph}");
    let mut all = Vec::new();
    blocks(&graph["entries"], &mut all);
    let paths: BTreeSet<&str> = all.iter().filter_map(|b| b["path"].as_str()).collect();
    for block in &all {
        let at = block["at"].as_str().unwrap();
        let entry = graph["definition"].pointer(at);
        let node = entry.map_or(&Value::Null, |entry| &entry["node"]);
        assert!(entry.is_some() && *node == block["node"], "{block}");
    }

    // One run goes to its end; the other fails in the first block and undoes `paid`.
    let mut ran = BTreeSet::new();
    for (id, send) in [("r1", false), ("r2", true)] {
        let options = CallOptions {
            run_id: Some(id.into()),
            ..CallOptions::default()
        };
        let request = json!({ "body": { "send": send } });
        let end = engine.call_with_options(ROOT, request, options).await;
        assert_eq!(end.is_err(), send, "{end:?}");
        let (_, run) = get(&app, &format!("/runs/{id}")).await;
        for step in run["steps"].as_array().unwrap() {
            let path = step["path"].as_str().unwrap().to_owned();
            // The steps of a workflow it calls are on that workflow's own canvas.
            if step["state"] == "succeeded" && !path.starts_with("ship:") {
                assert!(paths.contains(path.as_str()), "{path} not in {paths:?}");
                ran.insert(path);
            }
        }
    }
    for path in [
        "paid",
        "c1:yes",
        "c1:no",
        "p2:a",
        "p2:c0:b",
        "__wait:4",
        "undo:paid:refund",
    ] {
        assert!(ran.contains(path), "{path} not in {ran:?}");
    }
}

#[tokio::test]
async fn a_block_says_where_it_is_written() {
    let (app_, _) = app(0);
    let (_, graph) = get(&app_, &format!("/workflows/{ROOT}")).await;
    assert_eq!(
        graph["workflow"]["file"],
        "workflows/v1/orders/create/create.json"
    );
    assert_eq!(graph["workflow"]["editable"], true);
    assert_eq!(
        graph["workflow"]["triggers"],
        json!([{ "kind": "http", "of": "POST /orders" }])
    );
    let paid = &graph["entries"][0];
    assert_eq!(paid["lines"], json!({ "first": 5, "last": 9 }));
    assert_eq!(paid["undo"][0]["lines"], json!({ "first": 7, "last": 7 }));
    assert!(graph["entries"][1].get("lines").is_none());
    assert_eq!(graph["entries"][3]["calls"], "workflows/orders/ship@1");

    // An access rule's step comes before the file's, which keep their own lines.
    let (app_, _) = app(1);
    let (_, graph) = get(&app_, &format!("/workflows/{ROOT}")).await;
    assert_eq!(graph["entries"][0]["fromAccessRule"], true);
    assert!(graph["entries"][0].get("lines").is_none());
    assert_eq!(graph["entries"][1]["lines"]["first"], 5);

    let (status, body) = get(&app_, "/workflows/workflows/none@1").await;
    assert_eq!(
        (status, &body["error"]),
        (404, &json!("workflow_not_found"))
    );
}

#[tokio::test]
async fn the_map_says_who_hands_work_to_whom() {
    let (app, _) = app(0);
    let (_, map) = get(&app, "/map").await;
    assert_eq!(map["workflows"].as_array().unwrap().len(), 5);
    assert_eq!(
        map["workflows"][0]["shape"], "bdbpbwbbbbb",
        "a decision is followed by its first branch"
    );
    let ship = "workflows/orders/ship@1";
    assert_eq!(
        map["links"],
        json!([
            { "kind": "call", "from": ROOT, "at": "/steps/3", "to": ship },
            { "kind": "queue", "from": ROOT, "at": "/steps/5", "through": "emails", "to": "workflows/mail/send@1" },
            { "kind": "queue", "from": ROOT, "at": "/steps/6", "through": "nobody", "to": null },
            { "kind": "queue", "from": ROOT, "at": "/steps/7", "through": "${request.body.queue}", "to": null, "why": "dynamic" },
            { "kind": "channel", "from": ROOT, "at": "/steps/8", "through": "order:${request.body.id}", "to": "workflows/orders/live@1" },
            { "kind": "start", "from": ROOT, "at": "/steps/9", "to": ship },
            { "kind": "runs", "from": "workflows/mail/send@1", "to": "workflows/alerts/tell@1" }
        ])
    );
    let (_, one) = get(&app, &format!("/workflows/{ship}")).await;
    assert_eq!(one["links"].as_array().unwrap().len(), 2, "{one}");
}
