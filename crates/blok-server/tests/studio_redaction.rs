//! ADR 0030: every Studio route that reads runs hides secrets; the journal keeps them while the
//! run can resume, and an ended run keeps none (ADR 0030 addenda, CORE-39, BLOK-310).
//!
//! A durable login run suspends on an event, gets a signal carrying a card number, and is resumed
//! through the API. Every run route is walked, for the open run, the ended one and one that ended with
//! its secrets before BLOK-310: none shows the password, a token or the card.
#![allow(clippy::unwrap_used, clippy::panic, clippy::too_many_lines)]

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use blok_domain::{
    BlokError, Entry, JsonSchema, NodeContract, OnTimeout, OrderedInputs, Step, WaitEntry,
    WaitSpec, Workflow,
};
use blok_engine::{
    CallOptions, EngineBuilder, Fence, NodeContext, NodeHandler, RunJournal, RunStatus,
    StudioMetadataStore, TraceStore,
};
use blok_server::BlokServerBuilder;
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};
use tower::ServiceExt;

const PASSWORD: &str = "pw-pw-pw-pw-studio";
const TOKEN: &str = "tok-tok-tok-studio";
const REFRESH: &str = "rt_studio_refresh";
const CARD: &str = "4242424242424242";
const OLD: &str = "run_ended_before";
const RUN: &str = "run_login_studio";
const SESSION: &str = "sess-sess-studio";

struct Verify(NodeContract);

#[async_trait]
impl NodeHandler for Verify {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, _input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        Ok(json!({ "userId": "usr_1", "token": TOKEN, "refreshToken": REFRESH }))
    }
}

/// Echoes what it was given: the step token and the signal's card reach the run's output.
struct Finish(NodeContract);

#[async_trait]
impl NodeHandler for Finish {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        Ok(input)
    }
}

fn object(props: &[&str]) -> JsonSchema {
    let names: Vec<String> = props.iter().map(|n| (*n).to_owned()).collect();
    let props = names
        .iter()
        .map(|n| (n.clone(), JsonSchema::kind("string")))
        .collect();
    JsonSchema::object(props, names).closed()
}

fn step(name: &str, node: &str, inputs: &[(&str, &str)]) -> Entry {
    let mut ordered = OrderedInputs::new();
    for (key, value) in inputs {
        ordered.insert(*key, json!(value));
    }
    Entry::Step(Step {
        name: name.to_owned(),
        node: node.to_owned(),
        inputs: ordered,
        connect: BTreeMap::new(),
        sealed: BTreeMap::new(),
        stream: None,
        condition: None,
        each: None,
        concurrency: None,
        until: None,
        retries: None,
        deadline: None,
        off: false,
        never_store: false,
        on_error: None,
        catch: None,
        undo: None,
        output: None,
    })
}

fn login_workflow() -> Workflow {
    let confirm = Entry::Wait(WaitEntry {
        name: Some("confirm".to_owned()),
        wait: WaitSpec {
            duration: None,
            until: None,
            event: Some("confirm".to_owned()),
            timeout: None,
            on_timeout: OnTimeout::Fail,
        },
    });
    Workflow {
        input: None,
        schema: None,
        name: "Login".to_owned(),
        description: None,
        version: Some("1.0.0".to_owned()),
        trigger: None,
        steps: vec![
            step(
                "verify",
                "auth/verify@1",
                &[
                    ("email", "${request.body.email}"),
                    ("password", "${request.body.password}"),
                ],
            ),
            confirm,
            // It reads the session cookie, so the open run keeps it for its resume (BLOK-148).
            match step(
                "finish",
                "auth/finish@1",
                &[
                    ("userId", "${verify.userId}"),
                    ("token", "${verify.token}"),
                    ("refreshToken", "${verify.refreshToken}"),
                    ("cardNumber", "${confirm.payload.cardNumber}"),
                ],
            ) {
                Entry::Step(mut finish) => {
                    finish.condition = Some("${request.cookies.sid} != null".to_owned());
                    Entry::Step(finish)
                }
                other => other,
            },
        ],
        result: None,
        response: None,
        tags: std::collections::BTreeMap::new(),
        timeout: None,
        never_store: false,
        continuous: false,
    }
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, String) {
    let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(body)
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn every_studio_run_route_hides_the_login_secrets() {
    let store = Arc::new(MemoryStore::new());
    let mut verify = NodeContract::new(
        "auth/verify@1",
        object(&["email", "password"]),
        object(&["userId", "token", "refreshToken"]),
    );
    verify.effects = vec!["db".to_owned()];
    let finish_shape = object(&["userId", "token", "refreshToken", "cardNumber"]);
    let finish = NodeContract::new("auth/finish@1", finish_shape.clone(), finish_shape);
    let wf = login_workflow();
    let (engine, shapes) = EngineBuilder::new()
        .node(Arc::new(Verify(verify)))
        .node(Arc::new(Finish(finish)))
        .workflow("workflows/auth/login@1", wf.clone())
        .keep_values(blok_engine::KeepValues::All)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>)
        .build()
        .unwrap();
    let engine = Arc::new(engine);
    let workflows = vec![("workflows/auth/login@1".to_owned(), wf)];
    let app = BlokServerBuilder::new(Arc::clone(&engine), workflows, shapes)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>)
        .metadata_store(Arc::clone(&store) as Arc<dyn StudioMetadataStore>)
        .build()
        .unwrap()
        .into_router();

    let request = json!({
        "body": { "email": "a@b.dev", "password": PASSWORD },
        "cookies": { "sid": SESSION }
    });
    let options = CallOptions {
        run_id: Some(RUN.to_owned()),
        ..CallOptions::default()
    };
    let suspended = engine
        .call_with_options("workflows/auth/login@1", request, options)
        .await
        .unwrap_err();
    assert_eq!(suspended.code, blok_domain::CODE_WORKFLOW_SUSPENDED);
    // Suspended, the run keeps the input its resume replays.
    let open = store.get_run(RUN).await.unwrap().unwrap();
    assert_eq!(open.input["body"]["password"], PASSWORD);
    assert_eq!(open.input["cookies"]["sid"], SESSION);
    let open_view = call(&app, "GET", &format!("/__blok/api/runs/{RUN}"), None).await;
    assert_eq!(open_view.0, StatusCode::OK);
    for secret in [PASSWORD, SESSION] {
        assert!(!open_view.1.contains(secret), "open run shows {secret}");
    }

    let mut seen = Vec::new();
    let signal = json!({ "cardNumber": CARD, "otp": "991" });
    let signal_uri = format!("/__blok/api/runs/{RUN}/signals/confirm");
    seen.push((
        signal_uri.clone(),
        call(&app, "POST", &signal_uri, Some(signal)).await,
    ));
    // Open, its steps and the signal are stored as they are: the routes hide them.
    let step = store.get_step(RUN, "verify").await.unwrap().unwrap();
    assert_eq!(step["token"], TOKEN);
    // A run an older BLOK ended, which still holds what it answered.
    let mut old = store.get_run(RUN).await.unwrap().unwrap();
    old.run_id = OLD.to_owned();
    old.output = Some(json!({ "token": TOKEN, "cardNumber": CARD }));
    let lease = store.start_run(&old).await.unwrap();
    let fence = Fence {
        run_id: OLD.to_owned(),
        generation: lease.generation,
    };
    let ended = store.complete_run(&fence, RunStatus::Completed, old.output.as_ref(), None, 1);
    ended.await.unwrap();
    for run in [RUN, OLD] {
        for uri in [
            "/__blok/api/runs".to_owned(),
            "/__blok/runs".to_owned(),
            format!("/__blok/api/runs/{run}"),
            format!("/__blok/runs/{run}"),
            format!("/__blok/api/v1/runs/{run}"),
            format!("/__blok/api/runs/{run}/spans"),
        ] {
            let (status, body) = call(&app, "GET", &uri, None).await;
            assert_eq!(status, StatusCode::OK, "{uri}");
            for secret in [PASSWORD, TOKEN, REFRESH, CARD, SESSION] {
                assert!(!body.contains(secret), "{uri} shows {secret}");
            }
        }
    }
    let resume_uri = format!("/__blok/api/runs/{RUN}/resume");
    let resumed = call(&app, "POST", &resume_uri, None).await;
    assert_eq!(resumed.0, StatusCode::OK, "{}", resumed.1);
    seen.push((resume_uri, resumed));
    for (method, uri) in [
        ("GET", "/__blok/api/runs".to_owned()),
        ("GET", "/__blok/runs".to_owned()),
        (
            "GET",
            "/__blok/api/runs?workflow=workflows/auth/login@1".to_owned(),
        ),
        ("GET", format!("/__blok/api/runs/{RUN}")),
        ("GET", format!("/__blok/runs/{RUN}")),
        ("GET", format!("/__blok/api/runs/{RUN}/spans")),
        ("GET", format!("/__blok/runs/{RUN}/spans")),
        ("POST", format!("/__blok/runs/{RUN}/replay")),
        ("POST", format!("/__blok/api/runs/{RUN}/resume")),
        ("GET", "/__blok/metrics".to_owned()),
        ("GET", "/__blok/health".to_owned()),
        ("GET", "/__blok/workflows".to_owned()),
        ("GET", "/__blok/nodes".to_owned()),
        ("GET", format!("/__blok/api/v1/runs/{RUN}")),
    ] {
        seen.push((uri.clone(), call(&app, method, &uri, None).await));
    }

    let mut leaks = Vec::new();
    for (uri, (status, body)) in &seen {
        for secret in [PASSWORD, TOKEN, REFRESH, CARD, SESSION] {
            if body.contains(secret) {
                leaks.push(format!("{uri} ({status}) shows {secret}"));
            }
        }
    }
    assert!(leaks.is_empty(), "{} leaks: {leaks:#?}", leaks.len());
    let run: Value = serde_json::from_str(&seen[5].1.1).unwrap();
    assert_eq!(run["run"]["status"], "completed", "{run}");
    assert_eq!(run["run"]["input"]["body"]["password"], "[REDACTED]");
    assert_eq!(run["run"]["output"]["token"], "[REDACTED]");
    assert_eq!(run["run"]["output"]["cardNumber"], "[REDACTED]");
    assert_eq!(run["run"]["output"]["userId"], "usr_1");
    assert_eq!(run["run"]["input"]["body"]["email"], "a@b.dev");
    let resumed: Value = serde_json::from_str(&seen[1].1.1).unwrap();
    assert_eq!(resumed["output"]["token"], "[REDACTED]");

    // Ended, the run stores none of them (BLOK-310).
    let record = store.get_run(RUN).await.unwrap().unwrap();
    assert_eq!(record.input["body"]["password"], "[REDACTED]");
    assert_eq!(record.input["body"]["email"], "a@b.dev");
    assert_eq!(record.input["cookies"]["sid"], "[REDACTED]");
    assert_eq!(record.output.unwrap()["cardNumber"], "[REDACTED]");
    let verified = store.get_step(RUN, "verify").await.unwrap().unwrap();
    assert_eq!(verified["token"], "[REDACTED]");
    assert_eq!(verified["userId"], "usr_1");
}
