//! `blokctl dev --workers` runs the queue and cron workflows as they are on disk (BLOK-348): an
//! edited queue workflow takes the next job without a restart, the job in progress meanwhile
//! finishes on the version it started with, and a cron added later fires.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use reqwest::Client;
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");

fn write(dir: &Path, path: &str, text: &str) {
    let path = dir.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn workflow(dir: &Path, name: &str, trigger: &Value, steps: &Value, result: &Value) {
    let wf = json!({ "name": name, "description": "A workflow of the reload test.",
        "trigger": trigger, "steps": steps, "result": result });
    write(
        dir,
        &format!("workflows/v1/{name}/{name}.json"),
        &wf.to_string(),
    );
}

fn record(by: &str) -> Value {
    json!({ "name": "ran", "node": "db/write@1",
        "inputs": { "query": "record", "params": { "by": by } } })
}

/// The queue's workflow: the job waits as long as it says, then says which version ran it.
fn queue_workflow(dir: &Path, version: &str) {
    let rest =
        json!({ "name": "rest", "node": "jobs/rest@1", "inputs": { "ms": "${request.body.ms}" } });
    let trigger = json!({ "queue": { "name": "work" } });
    let steps = json!([rest, record(version)]);
    workflow(dir, "work", &trigger, &steps, &json!({ "ok": true }));
}

fn project(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-dev-workers-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let init = Command::new(BIN)
        .arg("--cwd")
        .arg(&dir)
        .args(["init", ".", "--runtimes", "runtime.nodejs"])
        .output()
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    write(
        &dir,
        "migrations/0001_ran.sql",
        "CREATE TABLE ran (id INTEGER PRIMARY KEY, by_whom TEXT NOT NULL);",
    );
    write(
        &dir,
        "queries/record.sql",
        "INSERT INTO ran (by_whom) VALUES (:by)",
    );
    write(
        &dir,
        "queries/ran.sql",
        "SELECT by_whom FROM ran ORDER BY id",
    );
    let contract = json!({ "id": "jobs/rest@1", "runtime": "runtime.nodejs",
        "input": { "type": "object", "required": ["ms"], "additionalProperties": false,
            "properties": { "ms": { "type": "integer" } } },
        "output": { "type": "object", "additionalProperties": false, "properties": {} } });
    write(
        &dir,
        "nodes/v1/rest/rest.contract.json",
        &contract.to_string(),
    );
    write(
        &dir,
        "nodes/v1/rest/rest.mjs",
        "export default async (input) => { await new Promise((r) => setTimeout(r, input.ms)); return {}; };",
    );
    queue_workflow(&dir, "v1");
    let body = json!({ "type": "object", "required": ["ms"], "properties": { "ms": { "type": "integer" } } });
    workflow(
        &dir,
        "add",
        &json!({ "http": { "method": "POST", "path": "/add", "body": body, "errors": { "invalid_input": 400 } } }),
        &json!([{ "name": "queued", "node": "queue/enqueue@1",
            "inputs": { "queue": "work", "payload": "${request.body}" } }]),
        &json!({ "ok": true }),
    );
    workflow(
        &dir,
        "ran",
        &json!({ "http": { "method": "GET", "path": "/ran" } }),
        &json!([{ "name": "found", "node": "db/query@1", "inputs": { "query": "ran" } }]),
        &json!({ "rows": "${found.rows}" }),
    );
    dir
}

struct Dev {
    child: Child,
    base: String,
    log: PathBuf,
    http: Client,
}

impl Drop for Dev {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Dev {
    async fn start(dir: &Path) -> Self {
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let log = dir.join("dev.log");
        let child = Command::new(BIN)
            .arg("--cwd")
            .arg(dir)
            .args(["dev", "--workers", "--port", &port.to_string()])
            .env_remove("DATABASE_URL")
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        let dev = Self {
            child,
            base: format!("http://127.0.0.1:{port}"),
            log,
            http: Client::builder().no_proxy().build().unwrap(),
        };
        dev.until("it serves", async || dev.ran().await.is_some())
            .await;
        dev
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    /// Waits up to a minute for `holds`, a slow machine's too.
    async fn until(&self, what: &str, holds: impl AsyncFn() -> bool) {
        let end = Instant::now() + Duration::from_mins(1);
        while Instant::now() < end {
            if holds().await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let ran = self.ran().await;
        panic!("never: {what}; ran {ran:?}\n{}", self.log());
    }

    /// Which versions ran, oldest first.
    async fn ran(&self) -> Option<Vec<String>> {
        let answer = self
            .http
            .get(format!("{}/ran", self.base))
            .send()
            .await
            .ok()?;
        let body: Value = answer.error_for_status().ok()?.json().await.ok()?;
        let rows = body["rows"].as_array()?.iter();
        rows.map(|row| Some(row["by_whom"].as_str()?.to_owned()))
            .collect()
    }

    async fn add(&self, ms: u64) {
        let sent = self.http.post(format!("{}/add", self.base));
        let answer = sent.json(&json!({ "ms": ms })).send().await.unwrap();
        assert!(answer.status().is_success(), "{answer:?}\n{}", self.log());
    }

    async fn until_ran(&self, versions: &[&str]) {
        let what = format!("ran {versions:?}");
        self.until(&what, async || {
            self.ran().await.is_some_and(|ran| ran == versions)
        })
        .await;
    }
}

#[tokio::test]
async fn an_edited_queue_and_a_new_cron_run_without_a_restart() {
    let dir = project("reload");
    let mut dev = Dev::start(&dir).await;
    dev.add(0).await;
    dev.until_ran(&["v1"]).await;

    // Taken by the first version, and still resting while the second takes the queue over.
    dev.add(6_000).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    queue_workflow(&dir, "v2");
    dev.until("the edit is loaded", async || {
        dev.log().contains("reloaded")
    })
    .await;
    dev.add(0).await;
    dev.until_ran(&["v1", "v2"]).await;
    dev.until_ran(&["v1", "v2", "v1"]).await;

    let every_second = json!({ "cron": { "schedule": "* * * * * *" } });
    let steps = json!([record("cron")]);
    workflow(&dir, "tick", &every_second, &steps, &json!({ "ok": true }));
    dev.until("the cron fires", async || {
        let ran = dev.ran().await.unwrap_or_default();
        ran.iter().any(|by| by == "cron")
    })
    .await;

    // The stop waits for the workers in charge now.
    let pid = dev.child.id().to_string();
    assert!(
        Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap()
            .success()
    );
    let end = Instant::now() + Duration::from_secs(30);
    let stopped = loop {
        match dev.child.try_wait().unwrap() {
            Some(status) => break Some(status),
            None if Instant::now() > end => break None,
            None => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    };
    assert!(
        stopped.is_some_and(|status| status.success()),
        "{stopped:?}\n{}",
        dev.log()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// BLOK-500: a step that may write reads what another process just wrote to the dev database, each
/// time, next to the workers and the journal on the same connection.
#[tokio::test]
async fn a_step_that_writes_reads_what_another_process_wrote() {
    let dir = project("outside");
    let contract = json!({ "id": "jobs/peek@1", "runtime": "runtime.nodejs", "effects": ["db"],
        "input": { "type": "object", "additionalProperties": false, "properties": {} },
        "output": { "type": "object", "additionalProperties": false, "required": ["by"],
            "properties": { "by": { "type": "string" } } } });
    write(
        &dir,
        "nodes/v1/peek/peek.contract.json",
        &contract.to_string(),
    );
    write(
        &dir,
        "nodes/v1/peek/peek.mjs",
        "export default async (_, ctx) => ({ by: (await ctx.sql('SELECT by_whom FROM ran WHERE id = 1')).rows[0].by_whom });",
    );
    let peek = |name: &str| json!({ "name": name, "node": "jobs/peek@1" });
    workflow(
        &dir,
        "peek",
        &json!({ "http": { "method": "GET", "path": "/peek" } }),
        &json!([peek("first"), peek("then")]),
        &json!({ "by": ["${first.by}", "${then.by}"] }),
    );
    let dev = Dev::start(&dir).await;
    for n in 0..12 {
        let by = format!("outside-{n}");
        write(
            &dir,
            "seeds/ran.sql",
            &format!("INSERT OR REPLACE INTO ran (id, by_whom) VALUES (1, '{by}');"),
        );
        let seeded = Command::new(BIN)
            .arg("--cwd")
            .arg(&dir)
            .args(["db", "seed"])
            .env_remove("DATABASE_URL")
            .output()
            .unwrap();
        assert!(seeded.status.success(), "{seeded:?}");
        let answer = dev.http.get(format!("{}/peek", dev.base)).send().await;
        let body: Value = answer.unwrap().json().await.unwrap();
        assert_eq!(body, json!({ "by": [by, by] }), "{}", dev.log());
    }
    drop(dev);
    let _ = std::fs::remove_dir_all(&dir);
}
