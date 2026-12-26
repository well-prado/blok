//! BLOK-416: `POST /__blok/api/runs/:id/cancel` and `/keys/:key/cancel` stop a run for a token with
//! the Studio scope, say who asked, and count it apart from the runs that failed.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::Request;
use blok_domain::Principal;
use blok_engine::{
    CallOptions, Engine, EngineBuilder, RunJournal, RunStatus, TraceRun, TraceStore,
};
use blok_http::{Authenticator, HttpRequest};
use blok_server::{BlokServerBuilder, ServerConfig};
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};
use tower::ServiceExt;

struct Operator;

#[async_trait]
impl Authenticator for Operator {
    async fn authenticate(&self, req: &HttpRequest) -> Option<Principal> {
        let sent = req.headers.get("authorization")?.first()?;
        (sent == "Bearer operator").then(|| Principal {
            subject: "ops_1".to_owned(),
            tenant_id: None,
            roles: vec![],
            scopes: vec!["blok:studio".to_owned()],
            claims: BTreeMap::new(),
        })
    }
}

fn bed() -> (Arc<MemoryStore>, Arc<Engine>, Router) {
    let store = Arc::new(MemoryStore::new());
    let workflow = json!({ "name": "Waits", "result": "paid",
        "steps": [{ "wait": { "event": "paid" } }] });
    let (engine, shapes) = EngineBuilder::new()
        .workflow(
            "workflows/waits@1",
            serde_json::from_value(workflow).unwrap(),
        )
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .build()
        .unwrap();
    let engine = Arc::new(engine);
    let app = BlokServerBuilder::new(Arc::clone(&engine), vec![], shapes)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>)
        .config(ServerConfig {
            studio_require_auth: true,
            enforce_runtime_readiness: false,
            ..ServerConfig::default()
        })
        .authenticator(Arc::new(Operator))
        .build()
        .unwrap()
        .into_router();
    (store, engine, app)
}

async fn waiting(engine: &Engine, id: &str, key: Option<&str>) {
    let options = CallOptions {
        run_id: Some(id.to_owned()),
        run_key: key.map(ToOwned::to_owned),
        ..CallOptions::default()
    };
    let call = engine.call_with_options("workflows/waits@1", json!({}), options);
    call.await.unwrap_err();
}

async fn send(app: &Router, method: &str, path: &str, token: bool, body: &str) -> (u16, Value) {
    let mut req = Request::builder().method(method).uri(path);
    if token {
        req = req.header("authorization", "Bearer operator");
    }
    let req = req.body(Body::from(body.to_owned())).unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

#[tokio::test]
async fn studio_stops_a_run_and_keeps_who_asked_and_why() {
    let (store, engine, app) = bed();
    waiting(&engine, "r1", None).await;
    let path = "/__blok/api/runs/r1/cancel";
    let why = r#"{"reason":"wrong order"}"#;

    assert_eq!(send(&app, "POST", path, false, why).await.0, 401);
    // No reason, an empty one, or a misspelled `undo`: nothing is stopped.
    for body in ["", r#"{"reason":" "}"#, r#"{"reason":"x","undoo":false}"#] {
        let (status, answer) = send(&app, "POST", path, true, body).await;
        assert_eq!(
            (status, &answer["error"]),
            (400, &json!("invalid_request")),
            "{body}"
        );
    }
    let run = store.get_run("r1").await.unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Waiting);

    let ended = json!({ "run": "r1", "status": "cancelled" });
    for _ in 0..2 {
        assert_eq!(
            send(&app, "POST", path, true, why).await,
            (200, ended.clone())
        );
    }
    let run = store.get_run("r1").await.unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Cancelled);
    let asked = run.cancel.unwrap();
    assert_eq!(
        (asked.reason.as_str(), asked.by.as_deref()),
        ("wrong order", Some("ops_1"))
    );

    waiting(&engine, "r2", Some("order-7")).await;
    let by_key = "/__blok/api/keys/order-7/cancel";
    let (status, answer) = send(&app, "POST", by_key, true, why).await;
    assert_eq!((status, &answer["run"]), (200, &json!("r2")));
    let (status, answer) = send(&app, "POST", by_key, true, why).await;
    assert_eq!((status, &answer["error"]), (404, &json!("run_not_found")));

    let (_, detail) = send(&app, "GET", "/__blok/api/runs/r1", true, "").await;
    assert_eq!(detail["run"]["status"], "cancelled");
    assert_eq!(detail["run"]["cancel"]["reason"], "wrong order");
    // Stopped runs, r1 and r2, are not counted as ones that failed.
    for (id, code) in [("r1", "run_cancelled"), ("r9", "timeout")] {
        let run = TraceRun {
            run_id: id.to_owned(),
            workflow_id: "workflows/waits@1".to_owned(),
            ok: false,
            error_code: Some(code.to_owned()),
            duration_ms: 1.0,
            started_at_ms: 1,
            trace_id: None,
            parent_span_id: None,
            facts: blok_engine::RunFacts::default(),
        };
        TraceStore::save_run(&*store, &run).await.unwrap();
    }
    let (_, counted) = send(&app, "GET", "/__blok/metrics", true, "").await;
    assert_eq!(
        (&counted["failed"], &counted["cancelled"]),
        (&json!(1), &json!(2))
    );
}
