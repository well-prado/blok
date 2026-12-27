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
use blok_agent::edge::HostTraffic;
use blok_agent::history::{History, live_dir, live_file};
use blok_agent::ledger::Ledger;
use blok_agent::mesh::NoopMesh;
use blok_agent::reboot::Machine;
use blok_agent::reconcile::{Reconciler, ReconcilerOptions};
use blok_cloud_core::types::{
    HeartbeatReply, HistoryQuery, InstanceTarget, Inventory, LogRequest, RebootSpec,
};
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
        history: None,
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

/// The inventory carries each app's requests by minute and the state of the log store; a request for a
/// past period is answered from that store, of the app it names only.
#[tokio::test]
async fn heartbeat_sends_the_traffic_and_answers_with_kept_lines() {
    let (url, m) = mock().await;
    let dir = tempfile::tempdir().unwrap();
    let f = fakes();
    let control = Arc::new(HttpControl::with_client(&url, TOKEN, client()));
    let opts = ReconcilerOptions::new("127.0.0.1", dir.path().join("env"));
    let rec = Reconciler::new(
        f.0.clone(),
        f.1.clone(),
        Arc::new(NoopMesh),
        control.clone(),
        opts,
    );
    let ledger = Arc::new(Ledger::open(&dir.path().join("ledger")).unwrap());
    let logs = dir.path().join("logs");
    let history = Arc::new(History::with_cap(&logs, 1 << 30).unwrap());
    for app in ["app_shop", "app_other"] {
        std::fs::create_dir_all(live_dir(&logs).join(app)).unwrap();
        let line = format!(
            "{} stderr F ERROR in {app}\n",
            chrono::Utc::now().to_rfc3339()
        );
        std::fs::write(live_file(&live_dir(&logs), app, "ins_gone"), line).unwrap();
    }
    history.collect(None).unwrap();
    let agent = Agent::new(
        "hst_1",
        dir.path().to_path_buf(),
        ledger,
        Arc::new(rec.unwrap()),
        None,
        control,
    )
    .with_history(history);
    agent.accept(config(1, vec![], &[])).unwrap();

    let answered = |requests, errors| {
        Some(vec![HostTraffic {
            host: "shop.test".into(),
            requests,
            errors,
            time_ms: requests * 10,
        }])
    };
    *f.1.traffic.lock().unwrap() = answered(100, 50);
    agent.heartbeat_once().await.unwrap();
    // The edge does not answer once: the next reading has it all.
    *f.1.traffic.lock().unwrap() = None;
    agent.heartbeat_once().await.unwrap();
    *f.1.traffic.lock().unwrap() = answered(130, 60);
    let to = (chrono::Utc::now() + chrono::Duration::minutes(1)).to_rfc3339();
    m.replies.lock().unwrap().push_back(HeartbeatReply {
        log_requests: vec![LogRequest {
            id: "lrq_h".into(),
            instance: "history".into(),
            tail: 1,
            history: Some(HistoryQuery {
                app: "app_shop".into(),
                from: "2020-01-01T00:00:00Z".into(),
                to,
                q: "error in".into(),
                warn: true,
                limit: 300,
            }),
        }],
        ..HeartbeatReply::default()
    });
    agent.heartbeat_once().await.unwrap();

    let inv = m.inventories.lock().unwrap();
    assert_eq!(
        inv[0].traffic.as_deref(),
        Some(&[][..]),
        "an edge that counts says so"
    );
    assert_eq!(inv[1].traffic.as_deref(), Some(&[][..]));
    let sums = inv[2]
        .traffic
        .iter()
        .flatten()
        .fold((0, 0, 0), |(r, e, t), m| {
            assert_eq!(m.app, "app_shop");
            (r + m.requests, e + m.errors, t + m.time_ms)
        });
    assert_eq!(sums, (30, 10, 300));
    assert_eq!(inv[2].logs.unwrap().days, 7);
    let posted = m.logs.lock().unwrap();
    assert_eq!(posted[0].0, "lrq_h");
    let lines = posted[0].1["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["text"], "ERROR in app_shop");
    assert_eq!(lines[0]["replica"], "ins_gone");
    assert_eq!(posted[0].1["until"], Value::Null);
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

/// The inventory says which boot the host is in. A config that names it reboots the host, from the
/// ledger too, and one left from before the reboot does nothing.
#[tokio::test]
async fn heartbeat_reports_the_boot_and_reboots_when_asked() {
    let (url, m) = mock().await;
    let dir = tempfile::tempdir().unwrap();
    let f = fakes();
    let control = Arc::new(HttpControl::with_client(&url, TOKEN, client()));
    let opts = ReconcilerOptions::new("127.0.0.1", dir.path().join("env"));
    let rec = Reconciler::new(
        f.0.clone(),
        f.1.clone(),
        Arc::new(NoopMesh),
        control.clone(),
        opts,
    );
    let ledger = Arc::new(Ledger::open(&dir.path().join("ledger")).unwrap());
    let root = dir.path().join("root");
    let boot_id = root.join("proc/sys/kernel/random/boot_id");
    std::fs::create_dir_all(boot_id.parent().unwrap()).unwrap();
    std::fs::create_dir_all(root.join("run")).unwrap();
    std::fs::write(&boot_id, "boot-1\n").unwrap();
    std::fs::write(root.join("run/reboot-required"), "").unwrap();
    let mark = root.join("rebooted");
    let touch = vec!["touch".to_owned(), mark.display().to_string()];
    let agent = Agent::new(
        "hst_1",
        dir.path().to_path_buf(),
        ledger,
        Arc::new(rec.unwrap()),
        None,
        control,
    )
    .with_machine(Machine::new(&root, touch));

    agent.heartbeat_once().await.unwrap();
    assert!(!mark.exists());
    let mut asked = config(2, vec![], &[]);
    asked.reboot = Some(RebootSpec {
        boot_id: "boot-1".into(),
    });
    m.replies.lock().unwrap().push_back(HeartbeatReply {
        config: Some(asked),
        ..HeartbeatReply::default()
    });
    agent.heartbeat_once().await.unwrap();
    assert!(mark.exists());

    std::fs::remove_file(&mark).unwrap();
    std::fs::write(&boot_id, "boot-2\n").unwrap();
    std::fs::remove_file(root.join("run/reboot-required")).unwrap();
    agent.heartbeat_once().await.unwrap();
    assert!(!mark.exists(), "the ledger still holds the request");
    let boots: Vec<_> = m
        .inventories
        .lock()
        .unwrap()
        .iter()
        .map(|i| i.boot.clone().map(|b| (b.id, b.reboot_required)))
        .collect();
    let boot = |id: &str, required| Some((id.to_owned(), required));
    assert_eq!(
        boots,
        [
            boot("boot-1", true),
            boot("boot-1", true),
            boot("boot-2", false)
        ]
    );
}
