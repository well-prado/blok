//! blok.json `rateLimits` (BLOK-342, ADR 0070) on `blokctl serve` as a real process: routes, a path
//! no route has and a file of `public/`; `blokctl check` on a limit nobody could count; and two
//! replicas that let through exactly the limit, with `BLOK_TEST_POSTGRES_URL`.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use blok_cli::{Cli, execute_cli};
use blok_domain::HostOs;
use blok_engine::FakeBinaryProbe;
use clap::Parser;
use reqwest::{Client, Response};
use serde_json::{Value, json};

fn write(dir: &Path, path: &str, text: &str) {
    let path = dir.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn set(dir: &Path, key: &str, value: Value) {
    let path = dir.join("blok.json");
    let mut doc: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    doc[key] = value;
    std::fs::write(path, doc.to_string()).unwrap();
}

fn api(limit: u32, refill: u32, shared: bool) -> Value {
    json!({ "api": { "paths": ["/api/*", "/logo.txt"], "limit": limit, "refill": refill, "per": "1h",
        "headers": "x-ratelimit", "shared": shared } })
}

async fn project(tag: &str, limits: Value) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-limits-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("bun", "1.4.5");
    let cli = Cli::parse_from(["blokctl", "init", ".", "--runtimes", "runtime.bun"]);
    execute_cli(cli, &dir, &probe).await.unwrap();
    for name in ["orders", "items"] {
        let wf = json!({
            "$schema": "../../../../.blok/project-workflow.schema.json",
            "name": format!("{name}/list"),
            "description": "A route of the limits test.",
            "trigger": { "http": { "method": "GET", "path": format!("/api/{name}") } },
            "steps": [{ "name": "said", "node": "data/map@1", "inputs": { "ok": true } }],
            "result": { "ok": true }
        });
        let path = format!("workflows/v1/{name}/list/list.json");
        write(&dir, &path, &wf.to_string());
    }
    write(&dir, "public/index.html", "<p>home</p>");
    write(&dir, "public/logo.txt", "logo");
    set(&dir, "rateLimits", limits);
    set(
        &dir,
        "defaults",
        json!({ "errorBody": [{ "prefix": "/api/", "contentType": "application/problem+json",
            "body": { "detail": "${remaining} of ${limit}" } }] }),
    );
    dir
}

struct Server {
    child: Child,
    base: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    async fn start(dir: &Path, db: &str) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .unwrap()
            .port();
        let child = Command::new(env!("CARGO_BIN_EXE_blokctl"))
            .arg("--cwd")
            .arg(dir)
            .args(["serve", "--host", "127.0.0.1"])
            .args(["--port", &port.to_string(), "--db", db])
            .env("BLOK_JWT_SECRET", "limits-test-secret-0123456789abcdef")
            .env_remove("DATABASE_URL")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let server = Self {
            child,
            base: format!("http://127.0.0.1:{port}"),
        };
        for _ in 0..300 {
            let ready = client().get(format!("{}/ready", server.base)).send().await;
            if ready.is_ok_and(|r| r.status().is_success()) {
                return server;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("no answer");
    }

    async fn get(&self, path: &str) -> Response {
        let get = client().get(format!("{}{path}", self.base));
        get.send().await.unwrap()
    }
}

fn client() -> Client {
    Client::builder().no_proxy().build().unwrap()
}

/// The status and what is left.
fn left(res: &Response) -> (u16, Option<&str>) {
    let left = res.headers().get("x-ratelimit-remaining");
    (res.status().as_u16(), left.map(|v| v.to_str().unwrap()))
}

fn sqlite(dir: &Path) -> String {
    format!("sqlite://{}?mode=rwc", dir.join("app.sqlite").display())
}

#[tokio::test(flavor = "multi_thread")]
async fn routes_and_unknown_paths_spend_one_limit() {
    let dir = project("one", api(4, 1, false)).await;
    let server = Server::start(&dir, &sqlite(&dir)).await;
    assert_eq!(left(&server.get("/api/orders").await), (200, Some("3")));
    assert_eq!(left(&server.get("/api/items/").await), (200, Some("2")));
    // Files, and what is not under the limit, are not counted.
    assert_eq!(left(&server.get("/logo.txt").await), (200, None));
    assert_eq!(left(&server.get("/nothing").await), (404, None));
    assert_eq!(left(&server.get("/health").await), (200, None));
    let unknown = server.get("/api/nothing").await;
    assert_eq!(left(&unknown), (404, Some("1")));
    let body: Value = unknown.json().await.unwrap();
    assert_eq!(body, json!({ "detail": "1 of 4" }));
    assert_eq!(left(&server.get("/api/orders").await), (200, Some("0")));
    for path in ["/api/nothing", "/api/orders"] {
        let refused = server.get(path).await;
        assert_eq!(left(&refused), (429, Some("0")), "{path}");
        assert_eq!(
            refused.headers()["content-type"],
            "application/problem+json"
        );
        assert!(refused.headers().contains_key("retry-after"));
        let body: Value = refused.json().await.unwrap();
        assert_eq!(body, json!({ "detail": "0 of 4" }), "{path}");
    }
}

/// BLOK-375: without any limit, a path no route has still answers in the app's shape.
#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_path_has_the_shape_of_its_prefix() {
    let dir = project("shape", json!({})).await;
    set(
        &dir,
        "defaults",
        json!({ "errorBody": [{ "prefix": "/api/",
            "body": { "message": "${message}", "code": "${code}", "path": "${path}" },
            "codes": { "not_found": { "status": 410 } } }] }),
    );
    let server = Server::start(&dir, &sqlite(&dir)).await;
    let unknown = server.get("/api/nothing?a=1").await;
    assert_eq!(left(&unknown), (410, None));
    let body: Value = unknown.json().await.unwrap();
    assert_eq!(
        body,
        json!({ "message": "No route for GET /api/nothing.", "code": "not_found", "path": "/api/nothing?a=1" })
    );
    let elsewhere = server.get("/nothing").await;
    assert_eq!(left(&elsewhere), (404, None));
    let body: Value = elsewhere.json().await.unwrap();
    assert_eq!(body["message"], "No route for GET /nothing.");
}

#[tokio::test(flavor = "multi_thread")]
async fn check_refuses_a_limit_nobody_could_count() {
    let dir = project("check", api(4, 9, false)).await;
    let check = |dir: &Path| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_blokctl"));
        let out = cmd.arg("--cwd").arg(dir).arg("check").output().unwrap();
        let said = [out.stdout, out.stderr].concat();
        (
            out.status.success(),
            String::from_utf8_lossy(&said).into_owned(),
        )
    };
    let (ok, said) = check(&dir);
    assert!(!ok && said.contains("rateLimits.api: refill"), "{said}");
    set(&dir, "rateLimits", api(4, 4, false));
    let (ok, said) = check(&dir);
    assert!(ok, "{said}");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_replicas_let_through_exactly_the_limit() {
    let Ok(url) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        eprintln!("skipped: BLOK_TEST_POSTGRES_URL is not set");
        return;
    };
    let limit = 120;
    let dir = project("two", api(limit, 1, true)).await;
    forget_counts(&url).await;
    let (a, b) = (
        Server::start(&dir, &url).await,
        Server::start(&dir, &url).await,
    );
    let asked = (0..300).map(|i| {
        let server = if i % 2 == 0 { &a } else { &b };
        server.get(if i % 3 == 0 {
            "/api/items"
        } else {
            "/api/orders"
        })
    });
    let answers = futures::future::join_all(asked).await;
    let passed: Vec<_> = answers.iter().filter(|r| r.status() == 200).collect();
    assert_eq!(passed.len(), limit as usize);
    // Each of them was told a number of its own, down to 0.
    let mut told: Vec<u32> = passed
        .iter()
        .map(|r| left(r).1.unwrap().parse().unwrap())
        .collect();
    told.sort_unstable();
    assert_eq!(told, (0..limit).collect::<Vec<_>>());
    assert!(
        answers
            .iter()
            .all(|r| [200, 429].contains(&r.status().as_u16()))
    );
}

/// Forgets the counts of older runs on a database that is kept.
async fn forget_counts(url: &str) {
    let store = blok_store_sql::SqlStore::connect(url).await.unwrap();
    let forget = blok_engine::SqlStatement {
        sql: "DELETE FROM blok_limits WHERE limit_key LIKE 'rateLimits:%'".to_owned(),
        params: Vec::new(),
        expect: None,
    };
    blok_engine::SqlGateway::run(&store, &[forget])
        .await
        .unwrap();
}
