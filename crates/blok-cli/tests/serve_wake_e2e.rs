//! `blokctl serve` as a real process tells a scale-to-zero platform when it next has work
//! (BLOK-136): once at boot, and again after the SIGTERM drain.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::process::{Child, Command, Stdio};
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

/// `serve --workers` on a free port, told of the platform.
fn serve(dir: &Path, dsn: &str, wake_url: &str, log: &Path) -> Child {
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port().to_string();
    drop(free);
    Command::new(env!("CARGO_BIN_EXE_blokctl"))
        .arg("--cwd")
        .arg(dir)
        .args(["serve", "--host", "127.0.0.1", "--port", &port])
        .args(["--db", dsn, "--workers"])
        .env("BLOK_JWT_SECRET", "wake-test-secret-0123456789abcdef")
        .env("BLOK_WAKE_URL", wake_url)
        .env("BLOK_WAKE_TOKEN", "bkw_p.sig")
        .env_remove("DATABASE_URL")
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(log).unwrap())
        .spawn()
        .unwrap()
}

fn terminate(child: &Child) {
    let pid = child.id().to_string();
    let sent = Command::new("kill").args(["-TERM", &pid]).status().unwrap();
    assert!(sent.success());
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
    let mut child = serve(&dir, &dsn, &url, &log);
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
    terminate(&child);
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

/// A source that looks at a feed, writes down when it did, and asks to be called 12 s later.
fn write_feed(dir: &Path) {
    let node = dir.join("nodes/v1/feed");
    let workflow = dir.join("workflows/v1/consume");
    std::fs::create_dir_all(&node).unwrap();
    std::fs::create_dir_all(&workflow).unwrap();
    let contract = json!({
        "id": "feed/listen@1", "description": "Looks at a feed every 12 seconds.",
        "effects": ["stream.source"], "errors": [],
        "reuse": { "checked": ["http/request@1"], "why": "A test's feed." },
        "input": { "type": "object", "properties": {}, "additionalProperties": false },
        "output": { "type": "object", "properties": { "nextAt": { "type": "integer" } },
                    "required": ["nextAt"], "additionalProperties": false }
    });
    std::fs::write(node.join("feed.contract.json"), contract.to_string()).unwrap();
    let handler = r#"import { appendFile } from "node:fs/promises";
export default async function execute(_input, ctx) {
  const now = Date.now();
  await appendFile(new URL("../../../looks", import.meta.url), `${now}\n`);
  await ctx.deliver([{ id: String(now), value: { at: now } }], now);
  return { nextAt: now + 12_000 };
}
"#;
    std::fs::write(node.join("feed.mjs"), handler).unwrap();
    let consume = json!({
        "$schema": "../../../.blok/project-workflow.schema.json",
        "name": "consume", "version": "1.0.0", "description": "Takes each item of the feed.",
        "trigger": { "stream": { "name": "feed", "group": "g", "maxAttempts": 3,
                                 "source": { "node": "feed/listen@1", "inputs": {} } } },
        "steps": [{ "name": "id", "node": "id/uuid@1", "inputs": {} }],
        "result": { "id": "${id.id}" }
    });
    std::fs::write(workflow.join("consume.json"), consume.to_string()).unwrap();
}

/// When the source looked, in unix ms.
fn looks(dir: &Path) -> Vec<i64> {
    let text = std::fs::read_to_string(dir.join("looks")).unwrap_or_default();
    text.lines().map(|line| line.parse().unwrap()).collect()
}

/// BLOK-472: an app whose source polls tells the platform the time of the next look, may be
/// stopped until then, and looks again once it is started.
#[tokio::test]
async fn an_app_with_a_polled_source_sleeps_until_its_next_look() {
    let dir = std::env::temp_dir().join(format!("blok-cli-wake-feed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    init_project(&dir).await;
    write_feed(&dir);
    let dsn = format!("sqlite://{}?mode=rwc", dir.join("app.sqlite").display());
    let (url, seen) = platform().await;
    let log = dir.join("serve.log");
    let hinted = || {
        let last = seen.lock().unwrap().last().map(|hint| hint.1.clone());
        let at = last?["next_at"].as_str()?.to_owned();
        let at = chrono::DateTime::parse_from_rfc3339(&at).unwrap();
        Some(at.timestamp_millis())
    };

    let mut child = serve(&dir, &dsn, &url, &log);
    eventually("the source never looked", &log, || looks(&dir).len() == 1).await;
    let next = looks(&dir)[0] + 12_000;
    eventually("no wake hint for the look", &log, || hinted() == Some(next)).await;
    terminate(&child);
    assert!(child.wait().unwrap().success());
    assert_eq!(hinted(), Some(next), "the time the platform wakes the app");

    // The platform wakes the app at that time.
    let left = next - chrono::Utc::now().timestamp_millis();
    tokio::time::sleep(Duration::from_millis(u64::try_from(left).unwrap_or(0))).await;
    assert_eq!(looks(&dir).len(), 1);
    let mut child = serve(&dir, &dsn, &url, &log);
    eventually("it did not look again", &log, || looks(&dir).len() == 2).await;
    assert!(looks(&dir)[1] >= next);
    // Stopped with the look under way or ended, it leaves a time to be woken at.
    terminate(&child);
    assert!(child.wait().unwrap().success());
    assert!(hinted().is_some_and(|at| at <= looks(&dir)[1] + 12_000));
    let _ = std::fs::remove_dir_all(&dir);
}
