//! `ctx.signal` (BLOK-463) on `blokctl serve --workers` as real processes: a run stopped through one
//! replica ends its working step at once in the replica that holds it, not at that one's next look
//! (ten seconds later), its undo gets what the handler returned, and a handler that ignores the
//! signal works to its end as before. On SQLite, and with two replicas on Postgres with
//! `BLOK_TEST_POSTGRES_URL`.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use blok_cli::{Cli, execute_cli};
use blok_domain::HostOs;
use blok_engine::FakeBinaryProbe;
use clap::Parser;
use reqwest::Client;
use serde_json::{Value, json};

fn write(dir: &Path, path: &str, text: &str) {
    let path = dir.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A part takes 50 ms; `heeds` is whether it looks at the signal.
const PARTS: &str = r#"import { setTimeout as sleep } from "node:timers/promises";

export default async function execute({ parts, heeds }, ctx) {
  let done = 0;
  while (done < parts && !(heeds && ctx.signal.aborted)) {
    await sleep(50);
    done += 1;
  }
  return { done };
}
"#;

fn workflow(dir: &Path, name: &str, rest: &Value) {
    let mut wf = json!({
        "$schema": "../../../../.blok/project-workflow.schema.json",
        "name": format!("jobs/{name}"),
        "description": "One of the test's workflows."
    });
    wf.as_object_mut()
        .unwrap()
        .extend(rest.as_object().unwrap().clone());
    let path = format!("workflows/v1/jobs/{name}/{name}.json");
    write(dir, &path, &wf.to_string());
}

fn workflows(dir: &Path) {
    let http = |method: &str, path: &str| {
        json!({ "http": { "method": method, "path": path, "errors": {
            "invalid_input": 400, "run_not_found": 404, "run_already_finished": 409,
            "run_key_busy": 409, "child_failed": 500 } } })
    };
    workflow(
        dir,
        "work",
        &json!({ "steps": [{
            "name": "parts", "node": "jobs/parts@1",
            "inputs": { "parts": "${request.body.parts}", "heeds": "${request.body.heeds}" },
            "undo": [{ "name": "undone", "node": "db/write@1", "inputs": { "query": "jobs/undone",
                "params": { "id": "${request.body.id}", "done": "${parts.done}" } } }]
        }] }),
    );
    // The same work, by a workflow that calls it as a step (BLOK-759).
    workflow(
        dir,
        "outer",
        &json!({ "steps": [{
            "name": "called", "node": "workflows/jobs/work@1",
            "inputs": { "id": "${request.body.id}", "parts": "${request.body.parts}",
                "heeds": "${request.body.heeds}" }
        }] }),
    );
    for (name, path, runs) in [("start", "/jobs", "work"), ("nest", "/nested", "outer")] {
        workflow(
            dir,
            name,
            &json!({ "trigger": http("POST", path), "steps": [{
                "name": "started", "node": "run/start@1",
                "inputs": { "workflow": format!("workflows/jobs/{runs}@1"),
                    "input": "${request.body}", "key": "job:${request.body.id}", "wait": false }
            }], "result": { "ok": true } }),
        );
    }
    workflow(
        dir,
        "stop",
        &json!({ "trigger": http("POST", "/jobs/:id/stop"), "steps": [{
            "name": "stopped", "node": "run/cancel@1",
            "inputs": { "key": "job:${request.params.id}", "reason": "The customer gave up." }
        }], "result": { "ok": true } }),
    );
    workflow(
        dir,
        "undone",
        &json!({ "trigger": http("GET", "/undone"), "steps": [{
            "name": "found", "node": "db/query@1", "inputs": { "query": "jobs/list" }
        }], "result": "${found.rows}" }),
    );
}

async fn project(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-signal-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("node", "24.1.0");
    let cli = Cli::parse_from(["blokctl", "init", ".", "--runtimes", "runtime.nodejs"]);
    execute_cli(cli, &dir, &probe).await.unwrap();
    let object = |fields: Value| {
        let names: Vec<&String> = fields.as_object().unwrap().keys().collect();
        json!({ "type": "object", "additionalProperties": false, "required": names, "properties": fields })
    };
    let contract = json!({
        "id": "jobs/parts@1",
        "description": "Works through the parts of a job.",
        "input": object(json!({ "parts": { "type": "integer" }, "heeds": { "type": "boolean" } })),
        "output": object(json!({ "done": { "type": "integer" } })),
        "errors": [],
        "effects": ["files"]
    });
    for (path, text) in [
        (
            "nodes/v1/jobs/parts/parts.contract.json",
            contract.to_string().as_str(),
        ),
        ("nodes/v1/jobs/parts/parts.mjs", PARTS),
        (
            "migrations/0001_signal_undone.sql",
            "CREATE TABLE signal_undone (id TEXT PRIMARY KEY, done INTEGER NOT NULL);",
        ),
        (
            "queries/jobs/undone.sql",
            "INSERT INTO signal_undone (id, done) VALUES (:id, :done)",
        ),
        (
            "queries/jobs/list.sql",
            "SELECT id, done FROM signal_undone",
        ),
    ] {
        write(&dir, path, text);
    }
    workflows(&dir);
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
    fn start(dir: &Path, db: &str, name: &str, args: &[&str]) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .unwrap()
            .port();
        let log = dir.join(format!("{name}.log"));
        let child = Command::new(env!("CARGO_BIN_EXE_blokctl"))
            .arg("--cwd")
            .arg(dir)
            .args(["serve", "--host", "127.0.0.1"])
            .args(args)
            .args(["--port", &port.to_string(), "--db", db])
            .env("BLOK_JWT_SECRET", "signal-test-secret-0123456789abcdef")
            .env_remove("DATABASE_URL")
            .env_remove("BLOK_RUN_LEASE_MS")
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

    async fn post(&self, path: &str, body: &Value) -> Value {
        let url = format!("{}{path}", self.base);
        let res = client().post(url).json(body).send().await.unwrap();
        let status = res.status();
        let answer = res.json().await.unwrap();
        assert!(status.is_success(), "{answer}\n{}", self.log());
        answer
    }

    /// What the undos wrote: the job, and how many parts they were told were done.
    async fn undone(&self) -> Vec<Value> {
        let res = client().get(format!("{}/undone", self.base)).send();
        res.await.unwrap().json().await.unwrap()
    }

    /// How long until the undo of `id` ran, and the parts it was told of.
    async fn until_undone(&self, id: &str) -> (Duration, i64) {
        let since = Instant::now();
        loop {
            let undone = self.undone().await;
            if let Some(row) = undone.iter().find(|row| row["id"] == id) {
                return (since.elapsed(), row["done"].as_i64().unwrap());
            }
            assert!(
                since.elapsed() < Duration::from_secs(60),
                "{undone:?}\n{}",
                self.log()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

/// `holder` works on each run; `other` is asked to start it and to stop it.
async fn a_step_hears_of_the_stop(holder: &Server, other: &Server) {
    for (id, path) in [("heeds", "/jobs"), ("called", "/nested")] {
        let job = json!({ "id": id, "parts": 1200, "heeds": true });
        other.post(path, &job).await;
        tokio::time::sleep(Duration::from_millis(800)).await;
        other.post(&format!("/jobs/{id}/stop"), &json!({})).await;
        let (took, done) = holder.until_undone(id).await;
        let log = holder.log();
        assert!(took < Duration::from_secs(1), "{id}: {took:?}\n{log}");
        assert!((1..1200).contains(&done), "{id} was told of {done} parts");
    }

    let job = json!({ "id": "ignores", "parts": 60, "heeds": false });
    other.post("/jobs", &job).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    other.post("/jobs/ignores/stop", &json!({})).await;
    let (took, done) = holder.until_undone("ignores").await;
    assert!(took > Duration::from_secs(1), "{took:?}");
    assert_eq!(done, 60, "it worked to its end");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_working_step_hears_that_its_run_was_stopped() {
    let dir = project("sqlite").await;
    let db = format!("sqlite://{}?mode=rwc", dir.join("app.sqlite").display());
    let server = Server::start(&dir, &db, "only", &["--workers"]);
    server.ready().await;
    a_step_hears_of_the_stop(&server, &server).await;
    drop(server);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn on_postgres_it_hears_through_the_other_replica() {
    let Ok(admin) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        eprintln!("skipped: no BLOK_TEST_POSTGRES_URL");
        return;
    };
    // A database of its own: the first migration of another test's app is not this one's.
    let name = format!("blok_signal_{}", std::process::id());
    let own = blok_store_sql::ScratchDatabase::create(&admin, &name)
        .await
        .unwrap();
    let dir = project("pg").await;
    let holder = Server::start(&dir, own.url(), "holder", &["--workers"]);
    holder.ready().await;
    // Without `--workers` it holds none of the runs.
    let other = Server::start(&dir, own.url(), "other", &[]);
    other.ready().await;
    a_step_hears_of_the_stop(&holder, &other).await;
    drop((holder, other));
    own.drop_database().await.unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
