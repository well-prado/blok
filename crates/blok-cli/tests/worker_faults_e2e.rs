//! A handler worker that dies, loops past its step timeout or crashes outside the handler, behind
//! a real `blokctl serve` (BLOK-49): the client always gets a declared answer, 503 `worker_lost`
//! with `Retry-After` or 504 `timeout`, never a bare 500, and the next request is served by a
//! fresh worker. Node.js, Bun and Python 3 (skipped, with a line on stderr, when not on PATH); the
//! engine-level cases for every fault, Go and Rust included, are in
//! `blok-triggers/src/local_worker/faults.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod resilience_common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use blok_domain::HostOs;
use blok_engine::FakeBinaryProbe;
use resilience_common::{Replica, client, fresh_dir, send, token};
use serde_json::{Value, json};

fn on_path(bin: &str) -> bool {
    Command::new(bin)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// A project made by `blokctl init` with `runtimes`, and the `worker-faults` fixture copied in.
async fn project(label: &str, runtimes: &str) -> PathBuf {
    use clap::Parser;
    let dir = fresh_dir(label);
    let probe = FakeBinaryProbe::new(HostOs::Linux)
        .with_binary("node", "22.0.0")
        .with_binary("bun", "1.4.0")
        .with_binary("python3", "3.12.0");
    let cli = blok_cli::Cli::parse_from(["blokctl", "init", ".", "--runtimes", runtimes]);
    blok_cli::execute_cli(cli, &dir, &probe)
        .await
        .unwrap_or_else(|e| panic!("blokctl init failed: {}", e.message));
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/worker-faults");
    copy_tree(&fixtures, &dir);
    dir
}

fn copy_tree(from: &Path, to: &Path) {
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// What one request answered: status, `Retry-After`, body, and how long it took.
struct Reply {
    status: u16,
    retry_after: Option<String>,
    body: Value,
    took: Duration,
}

async fn call(base: &str, route: &str, body: &Value) -> Reply {
    let started = Instant::now();
    let res = client()
        .post(format!("{base}/{route}"))
        .json(body)
        .send()
        .await
        .unwrap_or_else(|e| panic!("POST /{route} {body}: no answer: {e}"));
    let status = res.status().as_u16();
    let retry_after = res
        .headers()
        .get("retry-after")
        .map(|v| v.to_str().unwrap_or("").to_owned());
    let body = res.json().await.unwrap_or(Value::Null);
    Reply {
        status,
        retry_after,
        body,
        took: started.elapsed(),
    }
}

/// The first request that answers 200 within 10 s: a fresh worker took over.
async fn served_again(base: &str, route: &str, lang: &str) -> Reply {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let reply = call(base, route, &json!({ "mode": "ok" })).await;
        if reply.status == 200 {
            return reply;
        }
        assert!(
            Instant::now() < deadline,
            "{lang}: no worker served /{route} again: {} {}",
            reply.status,
            reply.body
        );
        // An answer before the fresh worker took over is still a declared one.
        assert!(
            matches!(reply.status, 503 | 504),
            "{lang}: {} {}",
            reply.status,
            reply.body
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Breaks the worker behind `route` three ways and checks every answer.
async fn every_fault(base: &str, route: &str, lang: &str) {
    let first = served_again(base, route, lang).await;
    let pid = first.body["pid"].clone();
    for mode in ["die", "crash"] {
        let reply = call(base, route, &json!({ "mode": mode })).await;
        assert_eq!(reply.status, 503, "{lang} {mode}: {}", reply.body);
        assert_eq!(reply.body["error"], "worker_lost", "{lang} {mode}");
        assert_eq!(reply.retry_after.as_deref(), Some("1"), "{lang} {mode}");
        let next = served_again(base, route, lang).await;
        assert_ne!(
            next.body["pid"], pid,
            "{lang} {mode}: a fresh worker serves"
        );
        eprintln!("{lang} {mode}: 503 worker_lost in {:?}", reply.took);
    }
    let reply = call(base, route, &json!({ "mode": "loop" })).await;
    assert_eq!(reply.status, 504, "{lang} loop: {}", reply.body);
    assert_eq!(reply.body["error"], "timeout", "{lang} loop");
    assert!(
        reply.took < Duration::from_secs(5),
        "{lang} loop answered after {:?} (timeoutMs 1500)",
        reply.took
    );
    eprintln!("{lang} loop: 504 timeout in {:?}", reply.took);
    // The looping worker is killed after its grace; until then a request may still land on it.
    served_again(base, route, lang).await;
}

/// A durable run whose worker dies answers 202 `retrying`, and `--workers` finishes it on a fresh
/// worker: the step's second attempt.
async fn durable_run_finishes(base: &str) {
    let reply = call(
        base,
        "fault-durable",
        &json!({ "mode": "die-first", "id": "durable-1" }),
    )
    .await;
    assert_eq!(reply.status, 202, "{}", reply.body);
    assert_eq!(reply.body["status"], "retrying", "{}", reply.body);
    let run_id = reply.body["runId"].as_str().unwrap().to_owned();
    let url = format!("{base}/__blok/api/runs/{run_id}");
    let bearer = format!("Bearer {}", token());
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let run = send(
            &client(),
            reqwest::Method::GET,
            &url,
            &[("authorization", bearer.as_str())],
            &Value::Null,
        )
        .await;
        let status = run.body["run"]["status"].as_str().unwrap_or("").to_owned();
        if status == "completed" {
            assert_eq!(run.body["run"]["output"]["attempt"], 2, "{}", run.body);
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the durable run never completed: {}",
            run.body
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn scenario(label: &str, runtimes: &str, routes: &[(&str, &str)], port: u16) {
    let dir = project(label, runtimes).await;
    let db = dir.join(".blok/faults.sqlite");
    let replica = Replica::start(&dir, db.to_str().unwrap(), port).await;
    for (route, lang) in routes {
        every_fault(&replica.base, route, lang).await;
    }
    durable_run_finishes(&replica.base).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nodejs_and_python_workers_that_break_answer_declared_errors() {
    if !on_path("node") {
        eprintln!("skip node and python: node is not on PATH");
        return;
    }
    let mut routes = vec![("fault", "node")];
    if on_path("python3") {
        routes.push(("pyfault", "python"));
    } else {
        eprintln!("skip python: python3 is not on PATH");
    }
    scenario(
        "faults-node",
        "runtime.nodejs,runtime.python3",
        &routes,
        3191,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bun_workers_that_break_answer_declared_errors() {
    if !on_path("bun") {
        eprintln!("skip bun: bun is not on PATH");
        return;
    }
    scenario("faults-bun", "runtime.bun", &[("fault", "bun")], 3192).await;
}
