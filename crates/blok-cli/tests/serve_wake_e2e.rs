//! `blokctl serve` as a real process tells a scale-to-zero platform when it next has work
//! (BLOK-136): once at boot, and again after the SIGTERM drain.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::post;
use blok_cli::{Cli, execute_cli};
use blok_domain::HostOs;
use blok_engine::{FakeBinaryProbe, SqlGateway, SqlStatement};
use clap::Parser;
use serde_json::{Value, json};

type Seen = Arc<Mutex<Vec<(String, Value)>>>;

/// The platform's `POST /v1/wake-hints` on a free port, recording bearer and body.
async fn platform() -> (String, Seen) {
    let seen: Seen = Arc::default();
    let app = Router::new()
        .route(
            "/v1/wake-hints",
            post(
                |State(seen): State<Seen>, headers: HeaderMap, body: axum::Json<Value>| async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default()
                        .to_owned();
                    seen.lock().unwrap().push((auth, body.0.clone()));
                    axum::Json(json!({ "project_id": "p", "next_at": body.0["next_at"] }))
                },
            ),
        )
        .with_state(Arc::clone(&seen));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    (format!("http://{addr}/v1/wake-hints"), seen)
}

async fn init_project(dir: &Path) {
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("bun", "1.4.5");
    let cli = Cli::parse_from(["blokctl", "init", ".", "--runtimes", "runtime.bun"]);
    execute_cli(cli, dir, &probe).await.unwrap();
}

/// A job queued for 2026-12-21T14:05:00Z, before `serve` boots.
async fn queue_delayed_job(dsn: &str) {
    let store = blok_store_sql::SqlStore::connect(dsn).await.unwrap();
    let statement = SqlStatement {
        sql: "INSERT INTO blok_dispatch (id, queue, payload_json, status, attempts, created_at_ms,
              run_after_ms) VALUES ('later', 'nobody', '{}', 'pending', 0, 1, 1797861900000)"
            .to_owned(),
        params: vec![],
        expect: None,
    };
    store.run(&[statement]).await.unwrap();
}

async fn eventually(what: &str, log: &Path, ok: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_mins(1);
    while Instant::now() < deadline {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!(
        "{what}:\n{}",
        std::fs::read_to_string(log).unwrap_or_default()
    );
}

#[tokio::test]
async fn serve_hints_its_next_wake_at_boot_and_after_the_drain() {
    let dir = std::env::temp_dir().join(format!("blok-cli-wake-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    init_project(&dir).await;
    let dsn = format!("sqlite://{}?mode=rwc", dir.join("app.sqlite").display());
    queue_delayed_job(&dsn).await;
    let (url, seen) = platform().await;
    let log = dir.join("serve.log");
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut child = Command::new(env!("CARGO_BIN_EXE_blokctl"))
        .arg("--cwd")
        .arg(&dir)
        .args(["serve", "--host", "127.0.0.1", "--port", &port.to_string()])
        .args(["--db", &dsn, "--workers"])
        .env("BLOK_JWT_SECRET", "wake-test-secret-0123456789abcdef")
        .env("BLOK_WAKE_URL", &url)
        .env("BLOK_WAKE_TOKEN", "bkw_p.sig")
        .env_remove("DATABASE_URL")
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    let want = json!({ "next_at": "2026-12-21T14:05:00.000Z" });
    let count = || seen.lock().unwrap().len();
    eventually("no wake hint at boot", &log, || count() >= 1).await;
    assert_eq!(
        seen.lock().unwrap()[0],
        ("Bearer bkw_p.sig".to_owned(), want.clone())
    );

    // An unchanged time is not sent again while awake; the drain sends it once more.
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(count(), 1);
    let pid = child.id().to_string();
    assert!(
        Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap()
            .success()
    );
    eventually("no wake hint after the drain", &log, || count() >= 2).await;
    let status = child.wait().unwrap();
    assert!(
        status.success(),
        "{}",
        std::fs::read_to_string(&log).unwrap()
    );
    assert_eq!(seen.lock().unwrap()[1].1, want);
    let _ = std::fs::remove_dir_all(&dir);
}
