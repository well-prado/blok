//! Pausing a workflow (BLOK-448) on `blokctl serve --workers` as a real process: while it is
//! paused its route answers 503, its tool an error, and its queue, stream, channel and failure
//! triggers start nothing; what a queue and a stream kept runs once it is resumed. The pause
//! outlives a restart and says who made it. On SQLite; on Postgres too, over two replicas, with
//! `BLOK_TEST_POSTGRES_URL`.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use blok_cli::{Cli, execute_cli};
use blok_domain::HostOs;
use blok_engine::FakeBinaryProbe;
use blok_http::sign_jwt_hs256;
use blok_store_sql::ScratchDatabase;
use clap::Parser;
use reqwest::{Client, Method};
use serde_json::{Value, json};

const SECRET: &str = "pause-test-secret-0123456789abcdefgh";
/// A pause holds on every replica within 2 s; and a run started before it has ended by then.
const SETTLE: Duration = Duration::from_secs(3);
/// The workflow of each trigger, and the name its runs write.
const KINDS: [&str; 6] = ["http", "tool", "queue", "stream", "channel", "failed"];

fn write(dir: &Path, path: &str, text: &str) {
    let path = dir.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn workflow(dir: &Path, name: &str, mut wf: Value) {
    wf["$schema"] = json!("../../../../.blok/project-workflow.schema.json");
    wf["name"] = json!(name);
    wf["description"] = json!("A workflow of the pause test.");
    let verb = name.split('/').next_back().unwrap();
    let path = format!("workflows/v1/{name}/{verb}.json");
    write(dir, &path, &wf.to_string());
}

async fn project(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-pause-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("bun", "1.4.5");
    let cli = Cli::parse_from(["blokctl", "init", ".", "--runtimes", "runtime.bun"]);
    execute_cli(cli, &dir, &probe).await.unwrap();
    let table = "CREATE TABLE ran (id TEXT PRIMARY KEY, kind TEXT NOT NULL);";
    write(&dir, "migrations/0001_ran.sql", table);
    let add = "INSERT INTO ran (id, kind) VALUES (:id, :kind)";
    write(&dir, "queries/ran/add.sql", add);
    let count = "SELECT kind, COUNT(*) AS n FROM ran GROUP BY kind";
    write(&dir, "queries/ran/count.sql", count);
    for (kind, trigger) in [
        (
            "http",
            json!({ "http": { "method": "POST", "path": "/kinds/http",
                "errors": { "random_unavailable": 500 } } }),
        ),
        (
            "tool",
            json!({ "mcp": { "description": "Notes that it ran." } }),
        ),
        ("queue", json!({ "queue": { "name": "mail" } })),
        (
            "stream",
            json!({ "stream": { "name": "events", "group": "notes", "maxAttempts": 3 } }),
        ),
        (
            "channel",
            json!({ "channel": { "on": ["news"], "every": "1h" } }),
        ),
        ("failed", json!({ "runs": { "workflows": ["work/*"] } })),
    ] {
        let steps = json!([
            { "name": "id", "node": "id/uuid@1" },
            { "name": "ran", "node": "db/write@1",
              "inputs": { "query": "ran/add", "params": { "id": "${id.id}", "kind": kind } } }
        ]);
        let wf = json!({ "trigger": trigger, "steps": steps, "result": { "ok": true } });
        workflow(&dir, &format!("kinds/{kind}"), wf);
    }
    around(&dir);
    dir
}

/// The routes that make each trigger due, and one that says what ran.
fn around(dir: &Path) {
    let route = |path: &str| json!({ "http": { "method": "POST", "path": path, "errors": { "broke": 500, "invalid_input": 500, "random_unavailable": 500 } } });
    let tell = json!([
        { "name": "job", "node": "queue/enqueue@1", "inputs": { "queue": "mail", "payload": { "a": 1 } } },
        { "name": "record", "node": "stream/append@1", "inputs": { "stream": "events", "value": { "a": 1 } } },
        { "name": "news", "node": "realtime/publish@1", "inputs": { "channel": "news" } }
    ]);
    let wf = json!({ "trigger": route("/tell"), "steps": tell, "result": { "ok": true } });
    workflow(dir, "work/tell", wf);
    for name in ["breaks", "breaks-too"] {
        let steps = json!([{ "name": "id", "node": "id/uuid@1" }, { "fail": "broke", "message": "It broke." }]);
        let wf = json!({ "trigger": route(&format!("/{name}")), "steps": steps, "result": {} });
        workflow(dir, &format!("work/{name}"), wf);
    }
    let seen =
        json!([{ "name": "found", "node": "db/query@1", "inputs": { "query": "ran/count" } }]);
    let http = json!({ "method": "GET", "path": "/ran" });
    let wf = json!({ "trigger": { "http": http }, "steps": seen, "result": { "rows": "${found.rows}" } });
    workflow(dir, "look/ran", wf);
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

impl Server {
    async fn start(dir: &Path, db: &str, name: &str) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .unwrap()
            .port();
        let log = dir.join(format!("{name}.log"));
        let child = Command::new(env!("CARGO_BIN_EXE_blokctl"))
            .arg("--cwd")
            .arg(dir)
            .args(["serve", "--workers", "--studio", "--host", "127.0.0.1"])
            .args(["--port", &port.to_string(), "--db", db])
            .env("BLOK_JWT_SECRET", SECRET)
            .env_remove("DATABASE_URL")
            .env_remove("BLOK_CRONS")
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        let server = Self {
            child,
            base: format!("http://127.0.0.1:{port}"),
            log,
        };
        for _ in 0..300 {
            let url = format!("{}/ready", server.base);
            let ready = client().get(url).send().await;
            if ready.is_ok_and(|r| r.status().is_success()) {
                return server;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("no answer:\n{}", server.log());
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    async fn ask(&self, method: Method, path: &str, body: &Value) -> (u16, Value) {
        let ana = json!({ "sub": "ana", "exp": 4_102_444_800_u64, "scope": "blok:studio" });
        let req = client()
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(sign_jwt_hs256(SECRET.as_bytes(), &ana));
        let res = req.json(body).send().await.unwrap();
        let status = res.status().as_u16();
        (status, res.json().await.unwrap_or_default())
    }

    async fn post(&self, path: &str) -> (u16, Value) {
        self.ask(Method::POST, path, &json!({})).await
    }

    async fn call_tool(&self) -> Value {
        let tools = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
        let (_, listed) = self.ask(Method::POST, "/mcp", &tools).await;
        let name = &listed["result"]["tools"][0]["name"];
        let call = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": name, "arguments": {} } });
        self.ask(Method::POST, "/mcp", &call).await.1["result"].clone()
    }

    /// How many runs of `kind` there were.
    async fn ran(&self, kind: &str) -> u64 {
        let (_, seen) = self.ask(Method::GET, "/ran", &json!({})).await;
        let rows = seen["rows"].as_array().unwrap().clone();
        let row = rows.iter().find(|row| row["kind"] == kind);
        row.map_or(0, |row| row["n"].as_u64().unwrap())
    }

    async fn until(&self, kind: &str, want: u64, secs: u64) {
        let since = Instant::now();
        while self.ran(kind).await < want {
            let late = since.elapsed() > Duration::from_secs(secs);
            assert!(!late, "{kind} did not run {want} times\n{}", self.log());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn all_ran(&self) -> Vec<u64> {
        let mut all = Vec::new();
        for kind in KINDS {
            all.push(self.ran(kind).await);
        }
        all
    }
}

fn client() -> Client {
    Client::builder().no_proxy().build().unwrap()
}

fn pause_of(kind: &str) -> String {
    format!("/__blok/api/v1/pauses/workflows/kinds/{kind}@1")
}

/// The route and the tool say the pause, and the other triggers have something waiting.
async fn asks_in_vain(server: &Server) {
    let (status, said) = server.post("/kinds/http").await;
    assert_eq!((status, &said["error"]), (503, &json!("workflow_paused")));
    let said = server.call_tool().await;
    assert_eq!(said["isError"], true, "{said}");
    assert!(said.to_string().contains("workflow_paused"), "{said}");
    assert_eq!(server.post("/tell").await.0, 200);
}

/// `other` is a second replica on Postgres, and the same one on SQLite.
async fn holds_back(one: &Server, other: &Server) {
    // It runs once by itself when it starts.
    one.until("channel", 1, 20).await;
    let why = json!({ "reason": "The provider is down." });
    for kind in KINDS {
        let (status, said) = one.ask(Method::PUT, &pause_of(kind), &why).await;
        assert_eq!((status, &said["by"]), (200, &json!("ana")), "{said}");
    }
    tokio::time::sleep(SETTLE).await;
    let before = one.all_ran().await;

    asks_in_vain(one).await;
    asks_in_vain(other).await;
    assert_eq!(one.post("/breaks").await.0, 500);
    tokio::time::sleep(SETTLE).await;
    assert_eq!(other.all_ran().await, before, "{}", one.log());

    let (_, listed) = other
        .ask(Method::GET, "/__blok/api/v1/pauses", &json!({}))
        .await;
    let pauses = listed["pauses"].as_array().unwrap();
    assert_eq!(pauses.len(), KINDS.len(), "{listed}");
    assert_eq!(pauses[0]["reason"], "The provider is down.");
}

/// Every workflow starts again; the second time there is nothing to resume.
async fn resume_all(server: &Server) {
    let none = json!({});
    for kind in KINDS {
        let (_, said) = server.ask(Method::DELETE, &pause_of(kind), &none).await;
        assert_eq!(said["resumed"], true, "{said}");
    }
    let (_, again) = server.ask(Method::DELETE, &pause_of("http"), &none).await;
    assert_eq!(again["resumed"], false, "{again}");
}

/// After a restart too, and then each goes on.
async fn goes_on(server: &Server) {
    let (status, _) = server.post("/kinds/http").await;
    assert_eq!(status, 503, "the pause ended with the process");
    let path = "/__blok/api/v1/workflows/workflows/kinds/queue@1";
    let (_, shown) = server.ask(Method::GET, path, &json!({})).await;
    assert_eq!(shown["workflow"]["paused"]["by"], "ana", "{shown}");

    let before = server.all_ran().await;
    resume_all(server).await;
    // What came meanwhile was kept: two jobs and two records.
    server.until("queue", before[2] + 2, 10).await;
    server.until("stream", before[3] + 2, 20).await;
    assert_eq!(server.post("/kinds/http").await.0, 200);
    assert_ne!(server.call_tool().await["isError"], true);
    assert_eq!(server.post("/breaks-too").await.0, 500);
    server.until("failed", 1, 20).await;
    tokio::time::sleep(SETTLE).await;
    let ran = server.all_ran().await;
    // The failure of while it was paused is not told late, and nothing ran twice.
    assert_eq!([ran[2], ran[3], ran[5]], [before[2] + 2, before[3] + 2, 1]);
    assert_eq!([ran[0], ran[1]], [before[0] + 1, before[1] + 1]);
}

async fn refuses(server: &Server) {
    let gone = "/__blok/api/v1/pauses/workflows/nobody@1";
    let (status, said) = server.ask(Method::PUT, gone, &json!({})).await;
    assert_eq!(
        (status, &said["error"]),
        (404, &json!("workflow_not_found"))
    );
    let bad = json!({ "why": "?" });
    assert_eq!(
        server.ask(Method::PUT, &pause_of("http"), &bad).await.0,
        400
    );
    let url = format!("{}{}", server.base, pause_of("http"));
    let anonymous = client().put(url).send().await.unwrap().status().as_u16();
    assert_eq!(anonymous, 401);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_workflow_starts_nothing() {
    let dir = project("sqlite").await;
    let db = format!("sqlite://{}?mode=rwc", dir.join("app.sqlite").display());
    let one = Server::start(&dir, &db, "one").await;
    refuses(&one).await;
    holds_back(&one, &one).await;
    drop(one);
    let again = Server::start(&dir, &db, "again").await;
    goes_on(&again).await;
    drop(again);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pause_holds_on_every_replica() {
    let Ok(admin) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        eprintln!("skipped: set BLOK_TEST_POSTGRES_URL to a login that may CREATE DATABASE");
        return;
    };
    let name = format!("blok_pause_{}", std::process::id());
    let scratch = ScratchDatabase::create(&admin, &name).await.unwrap();
    let dir = project("postgres").await;
    let a = Server::start(&dir, scratch.url(), "a").await;
    let b = Server::start(&dir, scratch.url(), "b").await;
    // The replica that did not hear of the pause itself holds it too.
    holds_back(&a, &b).await;
    drop(a);
    goes_on(&b).await;
    drop(b);
    scratch.drop_database().await.unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
