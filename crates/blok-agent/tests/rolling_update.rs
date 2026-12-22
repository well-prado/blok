//! Zero failed requests during a rolling update. `ProcessRuntime` runs two versions of a small HTTP
//! server (this test binary itself, in `helper_server` mode), `FileEdge` writes `edge.json`, and an
//! in-test reverse proxy reads it on every request while a load loop sends requests without pause.
//! The config goes generation 1 (v1) → 2 (v1 + v2) → 3 (v2, v1 draining) → 4 (v1 removed).
//! Asserts no request failed and v1 got SIGTERM only after the edge stopped sending it traffic.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::StatusCode;
use blok_agent::edge::FileEdge;
use blok_agent::mesh::NoopMesh;
use blok_agent::reconcile::{Reconciler, ReconcilerOptions};
use blok_agent::runtime::ProcessRuntime;
use blok_cloud_core::types::{HostConfig, InstanceState, InstanceTarget};
use common::{FakeControl, config, free_port, spec};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::sync::watch;

fn now_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

/// Not a test of its own: the instance the agent runs. Idle unless `BLOK_AGENT_TEST_SERVER` is set.
#[test]
fn helper_server() {
    if std::env::var("BLOK_AGENT_TEST_SERVER").is_err() {
        return;
    }
    let port: u16 = std::env::var("PORT").unwrap().parse().unwrap();
    let version = std::env::var("VERSION").unwrap();
    let marks = PathBuf::from(std::env::var("MARK_DIR").unwrap());
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async move {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .unwrap();
        let body = version.clone();
        let app = axum::Router::new().fallback(move || {
            let body = body.clone();
            async move { body }
        });
        let mut term =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();
        let stop = async move {
            term.recv().await;
            std::fs::write(
                marks.join(format!("{version}.sigterm")),
                now_ms().to_string(),
            )
            .unwrap();
        };
        axum::serve(listener, app)
            .with_graceful_shutdown(stop)
            .await
            .unwrap();
    });
}

struct Proxy {
    edge_file: PathBuf,
    http: reqwest::Client,
    next: AtomicU64,
    gone: String,
    first_without_gone_ms: AtomicU64,
}

/// Reads `edge.json` on every request, picks an upstream round-robin, forwards once (no retry).
async fn proxy(State(p): State<Arc<Proxy>>) -> (StatusCode, String) {
    let Ok(text) = std::fs::read_to_string(&p.edge_file) else {
        return (StatusCode::SERVICE_UNAVAILABLE, "no edge config".into());
    };
    let doc: serde_json::Value = serde_json::from_str(&text).unwrap();
    let upstreams: Vec<String> = doc["routes"][0]["upstreams"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|u| u.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    if upstreams.is_empty() {
        return (StatusCode::SERVICE_UNAVAILABLE, "no upstream".into());
    }
    if !upstreams.contains(&p.gone) {
        let _ = p.first_without_gone_ms.compare_exchange(
            0,
            now_ms(),
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
    }
    let n = usize::try_from(p.next.fetch_add(1, Ordering::Relaxed)).unwrap();
    let upstream = &upstreams[n % upstreams.len()];
    match p.http.get(format!("http://{upstream}/")).send().await {
        Ok(r) if r.status().is_success() => (StatusCode::OK, r.text().await.unwrap_or_default()),
        Ok(r) => (
            StatusCode::BAD_GATEWAY,
            format!("{upstream} answered {}", r.status()),
        ),
        Err(e) => (StatusCode::BAD_GATEWAY, format!("{upstream}: {e}")),
    }
}

#[derive(Default)]
struct Load {
    stop: AtomicBool,
    ok: AtomicU64,
    failed: AtomicU64,
    v2_seen: AtomicBool,
    failures: std::sync::Mutex<Vec<String>>,
}

async fn load_loop(url: String, load: Arc<Load>) {
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    while !load.stop.load(Ordering::SeqCst) {
        match http.get(&url).send().await {
            Ok(r) if r.status().is_success() => {
                load.ok.fetch_add(1, Ordering::Relaxed);
                if r.text().await.unwrap_or_default() == "v2" {
                    load.v2_seen.store(true, Ordering::SeqCst);
                }
            }
            other => {
                load.failed.fetch_add(1, Ordering::Relaxed);
                let why = match other {
                    Ok(r) => r.text().await.unwrap_or_default(),
                    Err(e) => e.to_string(),
                };
                load.failures.lock().unwrap().push(why);
            }
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

async fn wait_for(what: &str, mut check: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !check().await {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn env_for(control: &FakeControl, id: &str, version: &str, marks: &Path) {
    let env = BTreeMap::from([
        ("BLOK_AGENT_TEST_SERVER".to_owned(), "1".to_owned()),
        ("VERSION".to_owned(), version.to_owned()),
        ("MARK_DIR".to_owned(), marks.to_string_lossy().into_owned()),
    ]);
    control.env.lock().unwrap().insert(id.to_owned(), env);
}

async fn start_proxy(edge_file: PathBuf, gone: String) -> (String, Arc<Proxy>) {
    let state = Arc::new(Proxy {
        edge_file,
        http: reqwest::Client::builder().no_proxy().build().unwrap(),
        next: AtomicU64::new(0),
        gone,
        first_without_gone_ms: AtomicU64::new(0),
    });
    let app = axum::Router::new()
        .fallback(proxy)
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}/"), state)
}

/// The admin socket of the edge above, which reads the file on every request: any reload is done.
fn serve_admin(socket: &std::path::Path) {
    let listener = tokio::net::UnixListener::bind(socket).unwrap();
    tokio::spawn(async move {
        while let Ok((conn, _)) = listener.accept().await {
            let answer = service_fn(|_| async {
                let body = r#"{"loadedAt":"2026-01-01T00:00:00Z","skippedCertificates":[]}"#;
                Ok::<_, std::convert::Infallible>(hyper::Response::new(body.to_owned()))
            });
            let http = hyper::server::conn::http1::Builder::new();
            tokio::spawn(http.serve_connection(TokioIo::new(conn), answer));
        }
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn zero_failed_requests_during_a_rolling_update() {
    let tmp = tempfile::tempdir().unwrap();
    let marks = tmp.path().join("marks");
    std::fs::create_dir_all(&marks).unwrap();
    let edge_file = tmp.path().join("edge.json");
    let control = Arc::new(FakeControl::default());
    env_for(&control, "ins_v1", "v1", &marks);
    env_for(&control, "ins_v2", "v2", &marks);
    let exe = std::env::current_exe()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let command = [
        exe.as_str(),
        "helper_server",
        "--exact",
        "--nocapture",
        "--test-threads",
        "1",
    ];
    let runtime = ProcessRuntime::new(
        command.iter().map(|s| (*s).to_owned()).collect(),
        tmp.path(),
    )
    .unwrap()
    .with_stop_timeout(Duration::from_secs(10));
    let mut opts = ReconcilerOptions::new("127.0.0.1", tmp.path().join("env"));
    opts.drain = Duration::from_secs(1);
    let edge = Arc::new(FileEdge::new(&edge_file).unwrap());
    serve_admin(&edge_file.with_extension("sock"));
    let rec = Arc::new(
        Reconciler::new(Arc::new(runtime), edge, Arc::new(NoopMesh), control, opts).unwrap(),
    );
    let (tx, rx) = watch::channel::<Option<HostConfig>>(None);
    tokio::spawn(Arc::clone(&rec).run(rx, Duration::from_millis(100)));

    let (p1, p2) = (free_port(), free_port());
    let v1 = spec("ins_v1", "v1", p1, InstanceTarget::Running);
    let v2 = spec("ins_v2", "v2", p2, InstanceTarget::Running);
    let (url, proxy) = start_proxy(edge_file.clone(), format!("127.0.0.1:{p1}")).await;

    // Generation 1: v1 alone. Load starts once it serves.
    tx.send_replace(Some(config(1, vec![v1.clone()], &[p1])));
    let healthy = async |id: &str| {
        rec.statuses()
            .await
            .iter()
            .any(|s| s.id == id && s.state == InstanceState::Healthy)
    };
    wait_for("v1 healthy", async || {
        healthy("ins_v1").await && edge_file.exists()
    })
    .await;
    let load = Arc::new(Load::default());
    let workers: Vec<_> = (0..4)
        .map(|_| tokio::spawn(load_loop(url.clone(), load.clone())))
        .collect();
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Generation 2: v2 added to the instances and the upstreams; the edge takes it once healthy.
    tx.send_replace(Some(config(2, vec![v1.clone(), v2.clone()], &[p1, p2])));
    wait_for("v2 serving", async || load.v2_seen.load(Ordering::SeqCst)).await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Generation 3: v1 out of the upstreams and draining.
    let mut v1_draining = v1.clone();
    v1_draining.state = InstanceTarget::Draining;
    tx.send_replace(Some(config(3, vec![v1_draining, v2.clone()], &[p2])));
    let sigterm = marks.join("v1.sigterm");
    wait_for("v1 SIGTERM", async || sigterm.exists()).await;
    wait_for("v1 stopped", async || {
        rec.statuses()
            .await
            .iter()
            .any(|s| s.id == "ins_v1" && s.state == InstanceState::Stopped)
    })
    .await;

    // Generation 4: v1 removed.
    tx.send_replace(Some(config(4, vec![v2.clone()], &[p2])));
    wait_for("v1 removed", async || {
        rec.statuses().await.iter().all(|s| s.id != "ins_v1")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    load.stop.store(true, Ordering::SeqCst);
    for w in workers {
        w.await.unwrap();
    }

    let (ok, failed) = (
        load.ok.load(Ordering::SeqCst),
        load.failed.load(Ordering::SeqCst),
    );
    assert_eq!(
        failed,
        0,
        "failed requests: {:?}",
        load.failures.lock().unwrap()
    );
    assert!(ok > 100, "only {ok} requests went through");
    assert!(!marks.join("v2.sigterm").exists(), "v2 was never stopped");
    let sigterm_ms: u64 = std::fs::read_to_string(&sigterm)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let left_ms = proxy.first_without_gone_ms.load(Ordering::SeqCst);
    assert!(left_ms > 0, "the edge never dropped v1");
    assert!(
        sigterm_ms >= left_ms + 800,
        "v1 got SIGTERM {} ms after leaving the upstreams; the drain is 1 s",
        sigterm_ms.saturating_sub(left_ms)
    );
    eprintln!(
        "rolling update: {ok} requests, 0 failed; v1 SIGTERM {} ms after leaving the edge",
        sigterm_ms - left_ms
    );
}
