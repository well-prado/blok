//! Release triggers (BLOK-473, ADR 0082) on `blokctl serve --workers` as real processes: replicas
//! that start together run the workflow once, `/ready` does not wait for it, a failure that passes
//! is tried again, and the same files published again run nothing. On SQLite, and with three
//! replicas on Postgres with `BLOK_TEST_POSTGRES_URL`.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use blok_cli::{Cli, execute_cli};
use blok_domain::HostOs;
use blok_engine::FakeBinaryProbe;
use clap::Parser;
use reqwest::Client;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn write(dir: &Path, path: &str, text: &str) {
    let path = dir.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A service that holds its first answer for two seconds and then gives a 503; the others are 200.
struct Service {
    url: String,
    asked: Arc<AtomicUsize>,
}

impl Service {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/prices", listener.local_addr().unwrap());
        let asked = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&asked);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let first = count.fetch_add(1, Ordering::SeqCst) == 0;
                tokio::spawn(async move {
                    let mut buffer = [0; 4096];
                    let _ = socket.read(&mut buffer).await;
                    if first {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                    let status = if first { "503 Busy" } else { "200 OK" };
                    let answer = format!(
                        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{{}}"
                    );
                    let _ = socket.write_all(answer.as_bytes()).await;
                });
            }
        });
        Self { url, asked }
    }
}

fn sync(dir: &Path, url: &str, note: &str) {
    let wf = json!({
        "$schema": "../../../../.blok/project-workflow.schema.json",
        "name": "prices/sync",
        "description": note,
        "trigger": { "release": {} },
        "steps": [
            { "name": "asked", "node": "http/request@1", "inputs": { "url": url } },
            { "name": "id", "node": "id/uuid@1" },
            { "name": "ran", "node": "db/write@1", "inputs": { "query": "prices/ran", "params": {
                "id": "${id.id}", "version": "${request.body.version}",
                "previous": "${request.body.previous}" } } }
        ]
    });
    write(dir, "workflows/v1/prices/sync/sync.json", &wf.to_string());
}

async fn project(tag: &str, url: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-release-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("bun", "1.4.5");
    let cli = Cli::parse_from(["blokctl", "init", ".", "--runtimes", "runtime.bun"]);
    execute_cli(cli, &dir, &probe).await.unwrap();
    for (path, sql) in [
        (
            "migrations/0001_release_ran.sql",
            "CREATE TABLE release_ran (id TEXT PRIMARY KEY, version TEXT NOT NULL, previous TEXT);",
        ),
        (
            "queries/prices/ran.sql",
            "INSERT INTO release_ran (id, version, previous) VALUES (:id, :version, :previous)",
        ),
        (
            "queries/prices/list.sql",
            "SELECT version, previous FROM release_ran",
        ),
    ] {
        write(&dir, path, sql);
    }
    let list = json!({
        "$schema": "../../../../.blok/project-workflow.schema.json",
        "name": "prices/list",
        "description": "The versions that ran.",
        "trigger": { "http": { "method": "GET", "path": "/prices/list" } },
        "steps": [{ "name": "found", "node": "db/query@1", "inputs": { "query": "prices/list" } }],
        "result": "${found.rows}"
    });
    write(
        &dir,
        "workflows/v1/prices/list/list.json",
        &list.to_string(),
    );
    sync(&dir, url, "Syncs the prices.");
    dir
}

struct Server {
    child: Child,
    base: String,
    log: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn client() -> Client {
    Client::builder().no_proxy().build().unwrap()
}

impl Server {
    fn start(dir: &Path, db: &str, name: &str) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .unwrap()
            .port();
        let log = dir.join(format!("{name}.log"));
        let child = Command::new(env!("CARGO_BIN_EXE_blokctl"))
            .arg("--cwd")
            .arg(dir)
            .args(["serve", "--workers", "--host", "127.0.0.1"])
            .args(["--port", &port.to_string(), "--db", db])
            .env("BLOK_JWT_SECRET", "release-test-secret-0123456789abcdef")
            .env("BLOK_HTTP_ALLOW_PRIVATE", "1")
            .env_remove("DATABASE_URL")
            .env_remove("BLOK_CRONS")
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        Self {
            child,
            base: format!("http://127.0.0.1:{port}"),
            log,
        }
    }

    async fn ready(&self) {
        for _ in 0..600 {
            let ready = client().get(format!("{}/ready", self.base)).send().await;
            if ready.is_ok_and(|r| r.status().is_success()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no answer:\n{}", self.log());
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    async fn ran(&self) -> Vec<Value> {
        let res = client().get(format!("{}/prices/list", self.base)).send();
        res.await.unwrap().json().await.unwrap()
    }

    async fn until(&self, runs: usize) -> Vec<Value> {
        let since = Instant::now();
        loop {
            let ran = self.ran().await;
            if ran.len() >= runs {
                return ran;
            }
            assert!(
                since.elapsed() < Duration::from_secs(60),
                "{ran:?}\n{}",
                self.log()
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// `replicas` processes started at once, each ready.
async fn published(dir: &Path, db: &str, name: &str, replicas: usize) -> Vec<Server> {
    let started: Vec<_> = (0..replicas)
        .map(|n| Server::start(dir, db, &format!("{name}-{n}")))
        .collect();
    for server in &started {
        server.ready().await;
    }
    started
}

/// This publication leaves the `before` runs there were, and ends.
async fn runs_nothing(started: Vec<Server>, before: usize) {
    tokio::time::sleep(Duration::from_secs(2)).await;
    let ran = started[0].ran().await;
    assert_eq!(ran.len(), before, "{}", started[0].log());
}

/// The same `replicas` processes at once on `db`, for three publications.
async fn runs_once_for_each_version(tag: &str, db: impl Fn(&Path) -> String, replicas: usize) {
    let service = Service::start().await;
    let dir = project(tag, &service.url).await;
    let db = db(&dir);
    let publish = async |name: &str| published(&dir, &db, name, replicas).await;

    let first = publish("first").await;
    assert!(
        first[0].ran().await.is_empty(),
        "the app answers while it runs"
    );
    let ran = first[0].until(1).await;
    assert_eq!(ran[0]["previous"], Value::Null);
    assert_eq!(service.asked.load(Ordering::SeqCst), 2, "tried again once");
    drop(first);

    // The same files, published again.
    runs_nothing(publish("again").await, 1).await;

    sync(&dir, &service.url, "Syncs the prices, all of them.");
    let second = publish("second").await;
    let ran = second[0].until(2).await;
    let newest = ran.iter().find(|r| r["previous"] != Value::Null).unwrap();
    let oldest = ran.iter().find(|r| r["previous"] == Value::Null).unwrap();
    assert_eq!(newest["previous"], oldest["version"]);
    drop(second);

    // Back to the first version: it ran already.
    sync(&dir, &service.url, "Syncs the prices.");
    runs_nothing(publish("back").await, 2).await;
    assert_eq!(service.asked.load(Ordering::SeqCst), 3);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_published_version_runs_it_once() {
    let db = |dir: &Path| format!("sqlite://{}?mode=rwc", dir.join("app.sqlite").display());
    runs_once_for_each_version("sqlite", db, 1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn on_postgres_one_of_three_replicas_runs_it() {
    let Ok(admin) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        eprintln!("skipped: no BLOK_TEST_POSTGRES_URL");
        return;
    };
    // A database of its own: the first migration of another test's app is not this one's.
    let name = format!("blok_release_{}", std::process::id());
    let own = blok_store_sql::ScratchDatabase::create(&admin, &name)
        .await
        .unwrap();
    runs_once_for_each_version("pg", |_| own.url().to_string(), 3).await;
    own.drop_database().await.unwrap();
}
