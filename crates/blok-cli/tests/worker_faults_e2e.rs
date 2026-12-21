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
    // The looping worker takes no new request (BLOK-183): another serves the next one at once.
    let next = call(base, route, &json!({ "mode": "ok" })).await;
    assert_eq!(next.status, 200, "{lang} after loop: {}", next.body);
    assert!(
        next.took < Duration::from_secs(1),
        "{lang} after loop: served in {:?}",
        next.took
    );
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
    let deadline = Instant::now() + Duration::from_mins(1);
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

/// The processes `pid` started, from `/proc` (Linux).
fn children(pid: u32) -> Vec<u32> {
    let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
        return Vec::new();
    };
    tasks
        .flatten()
        .filter_map(|task| std::fs::read_to_string(task.path().join("children")).ok())
        .flat_map(|list| {
            list.split_whitespace()
                .filter_map(|p| p.parse().ok())
                .collect::<Vec<u32>>()
        })
        .collect()
}

/// Whether `pid` is a live process (a zombie is not).
fn running(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit_once(") ")
            .is_some_and(|(_, rest)| !rest.starts_with('Z'))
    })
}

/// BLOK-182: a `serve` killed with SIGKILL runs no destructor, yet its workers die with it, the
/// idle ones and one stuck in a handler's endless loop alike, instead of spinning on as orphans.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workers_die_with_a_serve_killed_with_sigkill() {
    if !on_path("node") || !on_path("python3") {
        eprintln!("skip: node or python3 is not on PATH");
        return;
    }
    let dir = project("faults-orphans", "runtime.nodejs,runtime.python3").await;
    let db = dir.join(".blok/faults.sqlite");
    let mut replica = Replica::start(&dir, db.to_str().unwrap(), 3193).await;
    served_again(&replica.base, "fault", "node").await;
    served_again(&replica.base, "pyfault", "python").await;
    // A request that loops in its handler, never answered: serve dies under it.
    let url = format!("{}/fault", replica.base);
    let looping = tokio::spawn(async move {
        let _ = client()
            .post(url)
            .json(&json!({ "mode": "loop" }))
            .send()
            .await;
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let workers = children(replica.pid());
    assert!(workers.len() >= 2, "serve started no workers: {workers:?}");
    replica.kill9();
    looping.abort();
    let killed = Instant::now();
    loop {
        let left: Vec<u32> = workers.iter().copied().filter(|p| running(*p)).collect();
        if left.is_empty() {
            break;
        }
        assert!(
            killed.elapsed() < Duration::from_secs(5),
            "workers {left:?} outlived serve"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    eprintln!(
        "{} workers gone {:?} after serve",
        workers.len(),
        killed.elapsed()
    );
}
