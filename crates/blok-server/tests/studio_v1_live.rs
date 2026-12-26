//! `GET /__blok/api/v1/live` (BLOK-436): a run and a workflow followed step by step, and picked up
//! where a dropped connection left off.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, BodyDataStream};
use axum::http::Request;
use blok_domain::{BlokError, ErrorCategory, JsonSchema, NodeContract, Workflow};
use blok_engine::{
    CallOptions, Engine, EngineBuilder, NodeContext, NodeHandler, RunJournal, TraceStore,
};
use blok_server::BlokServerBuilder;
use blok_store_memory::MemoryStore;
use futures::StreamExt;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tower::ServiceExt;

/// A step that ends when the test says so.
struct Gate(NodeContract, Arc<Semaphore>);

#[async_trait]
impl NodeHandler for Gate {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _: &NodeContext) -> Result<Value, BlokError> {
        self.1.acquire().await.unwrap().forget();
        if input["fail"] == true {
            let refused = ErrorCategory::Conflict;
            return Err(BlokError::new("refused", "No.", "test/gate@1", refused));
        }
        Ok(json!({}))
    }
}

struct App {
    router: Router,
    engine: Arc<Engine>,
    gate: Arc<Semaphore>,
}

/// `id` runs `one`, then the workflow `<id>-inner` (one step, `deep`), then `two`.
fn app(id: &str) -> App {
    let gate = Arc::new(Semaphore::new(0));
    let open = JsonSchema::default;
    let mut contract = NodeContract::new("test/gate@1", open(), open());
    contract.errors = vec!["refused".to_owned()];
    let inner = format!("{id}-inner");
    let step = |name: &str| json!({ "name": name, "node": "test/gate@1", "inputs": { "fail": "${request.body.fail}" } });
    let errors = json!({ "refused": 409 });
    let http = json!({ "method": "POST", "path": "/go", "errors": errors });
    let steps = json!([{ "name": "one", "node": "test/gate@1", "inputs": {} },
        { "name": "sub", "node": inner, "inputs": { "fail": false } }, step("two")]);
    let whole = |value: Value| serde_json::from_value::<Workflow>(value).unwrap();
    let workflows = vec![
        (
            id.to_owned(),
            whole(
                json!({ "name": id, "trigger": { "http": http }, "steps": steps, "result": { "token": "x" } }),
            ),
        ),
        (
            inner.clone(),
            whole(json!({ "name": inner, "steps": [step("deep")], "result": {} })),
        ),
    ];
    let store = Arc::new(MemoryStore::new());
    let mut builder = EngineBuilder::new()
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>)
        .node(Arc::new(Gate(contract, Arc::clone(&gate))));
    for (id, wf) in &workflows {
        builder = builder.workflow(id, wf.clone());
    }
    let (engine, shapes) = builder.build().unwrap();
    let engine = Arc::new(engine);
    let router = BlokServerBuilder::new(Arc::clone(&engine), workflows, shapes)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .trace_store(store as Arc<dyn TraceStore>)
        .build()
        .unwrap()
        .into_router();
    App {
        router,
        engine,
        gate,
    }
}

impl App {
    fn start(&self, id: &str, run: &str, fail: bool) -> JoinHandle<bool> {
        let (engine, id) = (Arc::clone(&self.engine), id.to_owned());
        let options = CallOptions {
            run_id: Some(run.to_owned()),
            ..CallOptions::default()
        };
        let request = json!({ "body": { "fail": fail }, "headers": {} });
        tokio::spawn(async move {
            let end = engine.call_with_options(&id, request, options).await;
            end.is_ok()
        })
    }

    async fn follow(&self, query: &str, last: Option<&str>) -> Stream {
        let mut req = Request::get(format!("/__blok/api/v1/live?{query}"));
        if let Some(last) = last {
            req = req.header("last-event-id", last);
        }
        let req = req.body(Body::empty()).unwrap();
        let answer = self.router.clone().oneshot(req).await.unwrap();
        assert_eq!(answer.status(), 200);
        Stream(answer.into_body().into_data_stream(), String::new())
    }

    async fn status(&self, query: &str) -> u16 {
        let req = Request::get(format!("/__blok/api/v1/live{query}"));
        let req = req.body(Body::empty()).unwrap();
        let answer = self.router.clone().oneshot(req).await.unwrap();
        answer.status().as_u16()
    }
}

#[derive(Debug)]
struct Heard {
    id: String,
    name: String,
    data: Value,
}

impl Heard {
    /// `step one running`, `state succeeded`, `run`.
    fn short(&self) -> String {
        let text = |key: &str| self.data[key].as_str().unwrap_or_default().to_owned();
        let words = match self.name.as_str() {
            "step" => vec![self.name.clone(), text("path"), text("state")],
            "state" => vec![self.name.clone(), text("state")],
            _ => vec![self.name.clone()],
        };
        words.join(" ")
    }
}

struct Stream(BodyDataStream, String);

impl Stream {
    /// The next event, or `None` once the stream is over.
    async fn next(&mut self) -> Option<Heard> {
        loop {
            if let Some((event, rest)) = self.1.split_once("\n\n") {
                let field = |name: &str| {
                    let line = event.lines().find_map(|l| l.strip_prefix(name));
                    line.map(|value| value.trim_start_matches(':').trim().to_owned())
                };
                let heard = field("event").map(|name| Heard {
                    id: field("id").unwrap_or_default(),
                    name,
                    data: serde_json::from_str(&field("data").unwrap()).unwrap(),
                });
                self.1 = rest.to_string();
                if heard.is_some() {
                    return heard;
                }
                continue;
            }
            let chunk = tokio::time::timeout(Duration::from_secs(10), self.0.next());
            let chunk = chunk.await.unwrap()?.unwrap();
            self.1.push_str(std::str::from_utf8(&chunk).unwrap());
        }
    }

    /// The next piece of news; the run sent whole beside them is looked over.
    async fn news(&mut self) -> Heard {
        loop {
            let heard = self.next().await.unwrap();
            if heard.name != "run" {
                return heard;
            }
        }
    }

    async fn expect(&mut self, words: &[&str]) -> Heard {
        let mut last = None;
        for expected in words {
            let heard = self.news().await;
            assert_eq!(heard.short(), *expected, "{heard:?}");
            last = Some(heard);
        }
        last.unwrap()
    }
}

#[tokio::test]
async fn a_run_is_followed_step_by_step_to_its_end() {
    let id = "workflows/live/steps@1";
    let app = app(id);
    let mut stream = app.follow("run=steps-1", None).await;
    stream.expect(&["unknown"]).await;
    let run = app.start(id, "steps-1", false);
    let heard = stream.expect(&["state running", "step one running"]).await;
    assert_eq!(heard.data["node"], "test/gate@1");
    assert_eq!(heard.data["workflow"], id);
    app.gate.add_permits(1);
    let heard = stream.expect(&["step one succeeded"]).await;
    assert!(heard.data["durationMs"].is_number(), "{heard:?}");
    // A step of a workflow it calls has its path in the run, and the call ends after it.
    stream.expect(&["step sub:deep running"]).await;
    app.gate.add_permits(1);
    stream
        .expect(&["step sub:deep succeeded", "step sub succeeded"])
        .await;
    stream.expect(&["step two running"]).await;
    app.gate.add_permits(1);
    stream
        .expect(&["step two succeeded", "state succeeded"])
        .await;
    assert!(run.await.unwrap());
    let whole = stream.next().await.unwrap();
    assert_eq!(whole.name, "run", "{whole:?}");
    assert_eq!(whole.data["run"]["status"], "completed", "{whole:?}");
    assert_eq!(stream.next().await.unwrap().name, "end");
    assert!(stream.next().await.is_none());

    // One that ended is answered whole, at once.
    let mut again = app.follow("run=steps-1", None).await;
    assert_eq!(again.next().await.unwrap().name, "run");
    assert_eq!(again.next().await.unwrap().name, "end");
    assert!(again.next().await.is_none());
}

#[tokio::test]
async fn a_dropped_connection_misses_no_step_and_repeats_none() {
    let id = "workflows/live/again@1";
    let app = app(id);
    let mut stream = app.follow("run=again-1", None).await;
    stream.expect(&["unknown"]).await;
    let run = app.start(id, "again-1", true);
    let last = stream.expect(&["state running", "step one running"]).await;
    drop(stream);
    app.gate.add_permits(2);
    // `two` is running by now, and nobody heard of it.
    while app.gate.available_permits() > 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let mut stream = app.follow("run=again-1", Some(&last.id)).await;
    let news = [
        "step one succeeded",
        "step sub:deep running",
        "step sub:deep succeeded",
        "step sub succeeded",
        "step two running",
    ];
    stream.expect(&news).await;
    app.gate.add_permits(1);
    let failed = stream.expect(&["step two failed"]).await;
    assert_eq!(failed.data["error"], "refused");
    assert_eq!(failed.data.get("message"), None);
    stream.expect(&["state failed"]).await;
    assert!(!run.await.unwrap());

    // A place this process does not know, as after a restart: the run is answered whole.
    let mut stream = app.follow("run=again-1", Some("gone:7")).await;
    assert_eq!(stream.next().await.unwrap().name, "run");
}

#[tokio::test]
async fn a_workflow_shows_all_its_runs_and_no_other() {
    let (id, other) = ("workflows/live/all@1", "workflows/live/other@1");
    let (app, beside) = (app(id), app(other));
    let mut stream = app.follow(&format!("workflow={id}"), None).await;
    stream.expect(&["open"]).await;
    beside.gate.add_permits(3);
    assert!(beside.start(other, "other-1", false).await.unwrap());
    let mut last = None;
    for run in ["all-1", "all-2"] {
        app.gate.add_permits(3);
        assert!(app.start(id, run, false).await.unwrap());
        for _ in 0..9 {
            let heard = stream.news().await;
            assert_eq!(heard.data["runId"], run, "{heard:?}");
            last = Some(heard);
        }
    }
    assert_eq!(last.unwrap().short(), "state succeeded");
    let mut back = app.follow(&format!("workflow={id}"), Some("gone:7")).await;
    back.expect(&["reset"]).await;
}

#[tokio::test]
async fn it_names_one_run_or_one_workflow() {
    let app = app("workflows/live/ask@1");
    assert_eq!(app.status("").await, 400);
    assert_eq!(app.status("?run=a&workflow=b").await, 400);
    assert_eq!(app.status("?workflow=workflows/nope@1").await, 404);
}
