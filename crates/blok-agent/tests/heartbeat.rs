//! The heartbeat against a mock control plane over HTTP: config applied through the ledger, a
//! lower generation refused and reported, log requests answered, the bearer token sent.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

mod common;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use blok_agent::AgentError;
use blok_agent::agent::Agent;
use blok_agent::control::{Control, HttpControl};
use blok_agent::ledger::Ledger;
use blok_agent::mesh::NoopMesh;
use blok_agent::reconcile::{Reconciler, ReconcilerOptions};
use blok_cloud_core::types::{HeartbeatReply, InstanceTarget, Inventory, LogRequest};
use common::{config, fakes, free_port, spec};
use serde_json::{Value, json};

#[derive(Default)]
struct Mock {
    inventories: Mutex<Vec<Inventory>>,
    replies: Mutex<VecDeque<HeartbeatReply>>,
    logs: Mutex<Vec<(String, Value)>>,
}

const TOKEN: &str = "bka_test";

fn authorized(h: &HeaderMap) -> bool {
    h.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {TOKEN}"))
}

async fn heartbeat(
    State(m): State<Arc<Mock>>,
    h: HeaderMap,
    Json(inv): Json<Inventory>,
) -> Result<Json<HeartbeatReply>, StatusCode> {
    if !authorized(&h) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    m.inventories.lock().unwrap().push(inv);
    Ok(Json(
        m.replies.lock().unwrap().pop_front().unwrap_or_default(),
    ))
}

async fn env(h: HeaderMap, Path(id): Path<String>) -> Result<Json<Value>, StatusCode> {
    if !authorized(&h) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(Json(json!({ "env": { "INSTANCE": id } })))
}

async fn logs(
    State(m): State<Arc<Mock>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Json<Value> {
    m.logs.lock().unwrap().push((id, body));
    Json(json!({ "ok": true }))
}

async fn mock() -> (String, Arc<Mock>) {
    let m = Arc::new(Mock::default());
    let app = Router::new()
        .route("/agent/v1/heartbeat", post(heartbeat))
        .route("/agent/v1/instances/:id/env", get(env))
        .route("/agent/v1/logs/:id", post(logs))
        .with_state(m.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), m)
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

#[tokio::test]
async fn heartbeat_applies_newer_configs_and_refuses_older_ones() {
    let (url, m) = mock().await;
    let dir = tempfile::tempdir().unwrap();
    let f = fakes();
    let control = Arc::new(HttpControl::with_client(&url, TOKEN, client()));
    let opts = ReconcilerOptions::new("127.0.0.1", dir.path().join("env"));
    let rec = Arc::new(
        Reconciler::new(
            f.0.clone(),
            f.1.clone(),
            Arc::new(NoopMesh),
            control.clone(),
            opts,
        )
        .unwrap(),
    );
    let ledger = Arc::new(Ledger::open(&dir.path().join("ledger")).unwrap());
    let agent = Agent::new(
        "hst_1",
        dir.path().to_path_buf(),
        ledger.clone(),
        rec.clone(),
        None,
        control,
    );
    let mut rx = agent.subscribe();

    let port = free_port();
    let cfg5 = config(
        5,
        vec![spec("ins_a", "rel_1", port, InstanceTarget::Running)],
        &[port],
    );
    let log_request = LogRequest {
        id: "lrq_1".into(),
        instance: "ins_a".into(),
        tail: 50,
    };
    m.replies.lock().unwrap().push_back(HeartbeatReply {
        config: Some(cfg5.clone()),
        log_requests: vec![log_request],
        next_heartbeat_ms: Some(2000),
    });
    let next = agent.heartbeat_once().await.unwrap();
    assert_eq!(next, Duration::from_secs(2));
    assert_eq!(ledger.generation(), 5);
    assert!(rx.has_changed().unwrap());
    let handed = rx.borrow_and_update().clone().unwrap();
    assert_eq!(handed.generation, 5);
    let posted = m.logs.lock().unwrap().clone();
    assert_eq!(posted[0].0, "lrq_1");
    assert_eq!(posted[0].1["lines"][0]["text"], "ins_a line 0");

    // The reconciler runs it (env fetched over HTTP with the token); the inventory says so.
    rec.reconcile(&handed).await;
    let env = f.0.instances.lock().unwrap()["ins_a"].env_file.clone();
    assert_eq!(env.as_deref(), Some("INSTANCE=ins_a\n"));
    m.replies.lock().unwrap().push_back(HeartbeatReply {
        config: Some(config(3, vec![], &[])),
        ..HeartbeatReply::default()
    });
    assert_eq!(
        agent.heartbeat_once().await.unwrap(),
        Duration::from_secs(10)
    );
    {
        let inv = m.inventories.lock().unwrap();
        assert_eq!(inv[0].generation_applied, 0);
        assert_eq!(inv[1].generation_applied, 5);
        assert_eq!(
            inv[1].instances[0].state,
            blok_cloud_core::types::InstanceState::Healthy
        );
        assert!((inv[1].resources.used_cpu - 0.5).abs() < f64::EPSILON);
    }
    // Generation 3 was refused: the ledger and the reconciler keep 5, the next inventory says why.
    assert_eq!(ledger.generation(), 5);
    assert!(!rx.has_changed().unwrap());
    agent.heartbeat_once().await.unwrap();
    let inv = m.inventories.lock().unwrap();
    let error = inv[2].error.clone().unwrap_or_default();
    assert!(error.contains("refused generation 3"), "{error}");
}

#[tokio::test]
async fn a_wrong_token_fails_the_heartbeat() {
    let (url, _m) = mock().await;
    let dir = tempfile::tempdir().unwrap();
    let f = fakes();
    let control = Arc::new(HttpControl::with_client(&url, "bka_wrong", client()));
    let opts = ReconcilerOptions::new("127.0.0.1", dir.path().join("env"));
    let rec = Arc::new(
        Reconciler::new(
            f.0.clone(),
            f.1.clone(),
            Arc::new(NoopMesh),
            control.clone(),
            opts,
        )
        .unwrap(),
    );
    let ledger = Arc::new(Ledger::open(&dir.path().join("ledger")).unwrap());
    let agent = Agent::new(
        "hst_1",
        dir.path().to_path_buf(),
        ledger,
        rec,
        None,
        control,
    );
    let err = agent.heartbeat_once().await.unwrap_err().to_string();
    assert!(err.contains("401"), "{err}");
}

/// A host that starts many sandboxes at once may ask too often: that is no answer about a sandbox, so its
/// agent asks again instead of ending it (CLOUD-273).
#[tokio::test]
async fn asked_too_often_is_asked_again_and_a_refusal_is_not() {
    for (status, again) in [(429, true), (503, true), (404, false)] {
        let status = StatusCode::from_u16(status).unwrap();
        let app = Router::new().fallback(move || async move { status });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let control = HttpControl::with_client(&url, TOKEN, client());
        let err = control.instance_env("ins_a").await.unwrap_err();
        assert_eq!(matches!(err, AgentError::Unreachable(_)), again, "{err}");
    }
}

#[tokio::test]
async fn a_config_for_another_host_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let f = fakes();
    let opts = ReconcilerOptions::new("127.0.0.1", dir.path().join("env"));
    let rec = Arc::new(
        Reconciler::new(
            f.0.clone(),
            f.1.clone(),
            Arc::new(NoopMesh),
            f.2.clone(),
            opts,
        )
        .unwrap(),
    );
    let ledger = Arc::new(Ledger::open(&dir.path().join("ledger")).unwrap());
    let agent = Agent::new(
        "hst_2",
        dir.path().to_path_buf(),
        ledger.clone(),
        rec,
        None,
        f.2.clone(),
    );
    assert!(agent.accept(config(1, vec![], &[])).is_err());
    assert_eq!(ledger.generation(), 0);
}
