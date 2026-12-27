//! Channel triggers (BLOK-328, ADR 0069) on `blokctl serve --workers` as a real process: a notice
//! sent at a commit starts one run, over every replica; what is said during a run starts one more;
//! a notice nobody sent is made up for by the periodic run; a replica killed hands its channels
//! over. `jobs/run` runs by itself only after an hour, so its runs came from a notice. On SQLite;
//! on Postgres too, over two replicas, with `BLOK_TEST_POSTGRES_URL`.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use blok_cli::{Cli, execute_cli};
use blok_domain::HostOs;
use blok_engine::FakeBinaryProbe;
use blok_http::sign_jwt_hs256;
use clap::Parser;
use reqwest::Client;
use serde_json::{Value, json};

const SECRET: &str = "channel-test-secret-0123456789abcdef";
/// Longer than a run takes to start, on a slow machine too.
const SETTLE: Duration = Duration::from_millis(400);

fn write(dir: &Path, path: &str, text: &str) {
    let path = dir.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn workflow(dir: &Path, name: &str, mut wf: Value) {
    wf["$schema"] = json!("../../../../.blok/project-workflow.schema.json");
    wf["name"] = json!(name);
    wf["description"] = json!("A workflow of the channel test.");
    let verb = name.split('/').next_back().unwrap();
    let path = format!("workflows/v1/{name}/{verb}.json");
    write(dir, &path, &wf.to_string());
}

async fn project(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-channel-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("bun", "1.4.5");
    let cli = Cli::parse_from(["blokctl", "init", ".", "--runtimes", "runtime.bun"]);
    execute_cli(cli, &dir, &probe).await.unwrap();
    for (path, sql) in [
        (
            "migrations/0001_jobs.sql",
            "CREATE TABLE jobs (id TEXT PRIMARY KEY, done BIGINT NOT NULL);
             CREATE TABLE ran (id TEXT PRIMARY KEY, by_whom TEXT NOT NULL);",
        ),
        (
            "queries/jobs/add.sql",
            "INSERT INTO jobs (id, done) VALUES (:id, 0)",
        ),
        (
            "queries/jobs/finish.sql",
            "UPDATE jobs SET done = 1 WHERE done = 0",
        ),
        (
            "queries/jobs/ran.sql",
            "INSERT INTO ran (id, by_whom) VALUES (:id, :by)",
        ),
        (
            "queries/jobs/look.sql",
            "SELECT (SELECT COUNT(*) FROM jobs WHERE done = 0) AS waiting,
                    (SELECT COUNT(*) FROM ran WHERE by_whom = 'run') AS runs,
                    (SELECT COUNT(*) FROM ran WHERE by_whom = 'sweep') AS sweeps,
                    (SELECT MAX(owner_id) FROM blok_leases WHERE scope = 'channel' AND lease_key = 'workflows/jobs/run@1') AS owner",
        ),
    ] {
        write(&dir, path, sql);
    }
    routes(&dir);
    background(&dir);
    dir
}

fn routes(dir: &Path) {
    let add = json!({ "name": "added", "node": "db/write@1",
        "inputs": { "query": "jobs/add", "params": { "id": "${request.body.id}" } } });
    let tell =
        json!({ "name": "told", "node": "realtime/publish@1", "inputs": { "channel": "jobs" } });
    let body = json!({ "type": "object", "required": ["id"], "properties": { "id": { "type": "string" } } });
    for (verb, steps) in [
        (
            "add",
            json!([{ "transaction": "write", "steps": [add, tell] }]),
        ),
        ("quiet", json!([add])),
    ] {
        let http = json!({ "method": "POST", "path": format!("/jobs/{verb}"),
            "errors": { "invalid_input": 400 }, "body": body });
        let wf = json!({ "trigger": { "http": http }, "steps": steps, "result": { "ok": true } });
        workflow(dir, &format!("jobs/{verb}"), wf);
    }
    workflow(
        dir,
        "jobs/look",
        json!({
            "trigger": { "http": { "method": "GET", "path": "/jobs" } },
            "steps": [{ "name": "found", "node": "db/query@1", "inputs": { "query": "jobs/look" } }],
            "result": "${found.rows.0}"
        }),
    );
}

fn background(dir: &Path) {
    let runs = |who: &str| {
        json!([
            { "name": "id", "node": "id/uuid@1" },
            { "name": "ran", "node": "db/write@1", "inputs": { "query": "jobs/ran",
                "params": { "id": "${id.id}", "by": who } } }
        ])
    };
    let mut steps = runs("${request.body.who}");
    steps.as_array_mut().unwrap().push(
        json!({ "name": "finished", "node": "db/write@1", "inputs": { "query": "jobs/finish" } }),
    );
    let on = json!({ "on": ["jobs"], "every": "1h", "body": { "who": "run" } });
    workflow(
        dir,
        "jobs/run",
        json!({ "trigger": { "channel": on }, "steps": steps }),
    );
    let on = json!({ "on": ["nobody"], "every": "1s" });
    workflow(
        dir,
        "jobs/sweep",
        json!({ "trigger": { "channel": on }, "steps": runs("sweep") }),
    );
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
    async fn start(dir: &Path, db: &str, name: &str) -> Self {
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
            .env("BLOK_JWT_SECRET", SECRET)
            .env("BLOK_FREEZE_TOKEN", SECRET)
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
            let ready = client().get(format!("{}/ready", server.base)).send().await;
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

    async fn add(&self, verb: &str, id: &str) {
        let post = client().post(format!("{}/jobs/{verb}", self.base));
        let res = post.json(&json!({ "id": id })).send().await.unwrap();
        assert!(res.status().is_success(), "{}", res.text().await.unwrap());
    }

    async fn look(&self) -> Value {
        let res = client().get(format!("{}/jobs", self.base)).send().await;
        res.unwrap().json().await.unwrap()
    }

    /// Waits until `field` is at least `want`; how long that took.
    async fn until(&self, field: &str, want: u64, secs: u64) -> Duration {
        let since = Instant::now();
        loop {
            let now = self.look().await;
            if now[field].as_u64().unwrap() >= want {
                return since.elapsed();
            }
            assert!(
                since.elapsed() < Duration::from_secs(secs),
                "{field} is not {want}: {now}\n{}",
                self.log()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn runs(&self) -> u64 {
        self.look().await["runs"].as_u64().unwrap()
    }

    /// Whether this process holds `jobs/run`: its lease names it by pid.
    async fn holds(&self) -> bool {
        let owner = self.look().await["owner"].clone();
        owner
            .as_str()
            .is_some_and(|o| o.ends_with(&format!("-{}", self.child.id())))
    }

    /// SIGTERM; whether it stopped cleanly.
    async fn stop(&mut self) -> bool {
        let pid = self.child.id().to_string();
        let sent = Command::new("kill").args(["-TERM", &pid]).status();
        assert!(sent.unwrap().success());
        let since = Instant::now();
        for _ in 0..200 {
            if let Some(status) = self.child.try_wait().unwrap() {
                // Under the 5 s between two asks for a channel's lease (BLOK-545).
                assert!(since.elapsed() < Duration::from_secs(4), "slow to stop");
                return status.success();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }
}

/// `writer` is another replica on Postgres.
async fn holds(server: &Server, writer: &Server) {
    // It runs once by itself, for what was said while nobody listened.
    server.until("runs", 1, 20).await;
    tokio::time::sleep(SETTLE).await;
    assert_eq!(server.runs().await, 1);

    // One notice, one run, whichever replica sent it and however many heard it.
    for i in 0..10 {
        let from = if i % 2 == 0 { server } else { writer };
        from.add("add", &format!("one-{i}")).await;
        server.until("runs", 2 + i, 5).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(SETTLE).await;
    let seen = server.look().await;
    assert_eq!((&seen["runs"], &seen["waiting"]), (&json!(11), &json!(0)));

    gathers(server, writer).await;
    belongs_to_the_app(server).await;
}

async fn gathers(server: &Server, writer: &Server) {
    // A burst is gathered: fewer runs than notices, and none of its jobs is left.
    let burst: Vec<_> = (0..60).map(|i| format!("burst-{i}")).collect();
    futures::future::join_all(burst.iter().map(|id| writer.add("add", id))).await;
    tokio::time::sleep(SETTLE).await;
    let seen = server.look().await;
    assert_eq!(seen["waiting"], 0, "{seen}");
    assert!(seen["runs"].as_u64().unwrap() < 11 + 60, "{seen}");

    // Nobody tells `nobody`, and its workflow runs every second all the same.
    let sweeps = server.look().await["sweeps"].as_u64().unwrap();
    server.until("sweeps", sweeps + 2, 10).await;
}

/// Nobody from outside joins or tells a channel that starts a workflow.
async fn belongs_to_the_app(server: &Server) {
    let ana = json!({ "sub": "ana", "exp": 4_102_444_800_u64 });
    let ana = sign_jwt_hs256(SECRET.as_bytes(), &ana);
    let tell = async |channel: &str| {
        let url = format!("{}/__blok/realtime/publish/{channel}", server.base);
        let post = client().post(url).bearer_auth(&ana);
        let sent = post.json(&json!({ "event": "x", "payload": {} }));
        sent.send().await.unwrap().status().as_u16()
    };
    assert_eq!(tell("jobs").await, 403);
    assert_eq!(tell("lobby").await, 202);
}

/// The host froze the process, and what was said meanwhile is gone: it runs once by itself.
async fn runs_after_a_freeze(server: &Server) {
    let runs = server.runs().await;
    let ask = |what: &str| {
        let post = client().post(format!("{}/__blok/{what}", server.base));
        post.bearer_auth(SECRET).send()
    };
    let mut frozen = false;
    for _ in 0..20 {
        frozen = ask("freeze").await.unwrap().status().is_success();
        if frozen {
            break;
        }
    }
    assert!(frozen, "{}", server.log());
    assert!(ask("thaw").await.unwrap().status().is_success());
    server.until("runs", runs + 1, 5).await;
    tokio::time::sleep(SETTLE).await;
    assert_eq!(server.runs().await, runs + 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_notice_starts_the_workflow() {
    let dir = project("sqlite").await;
    let db = format!("sqlite://{}?mode=rwc", dir.join("app.sqlite").display());
    let mut one = Server::start(&dir, &db, "one").await;
    // The writer is the same server: SQLite has one process.
    let same = Server {
        child: Command::new("true").spawn().unwrap(),
        base: one.base.clone(),
        log: one.log.clone(),
    };
    holds(&one, &same).await;
    runs_after_a_freeze(&one).await;
    let runs = one.runs().await;
    assert!(one.stop().await, "{}", one.log());
    // It let go of the lease: the next process runs at once, not after 15 s.
    let next = Server::start(&dir, &db, "next").await;
    next.until("runs", runs + 1, 3).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn on_postgres_one_replica_runs_what_all_hear() {
    let Ok(admin) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        eprintln!("skipped: no BLOK_TEST_POSTGRES_URL");
        return;
    };
    let name = format!("blok_channel_{}", std::process::id());
    let own = blok_store_sql::ScratchDatabase::create(&admin, &name)
        .await
        .unwrap();
    let dir = project("pg").await;
    let a = Server::start(&dir, own.url(), "a").await;
    let b = Server::start(&dir, own.url(), "b").await;
    // LISTEN starts right after boot.
    tokio::time::sleep(Duration::from_millis(500)).await;
    holds(&a, &b).await;

    // The replica that ran them is killed while a job comes in unheard: the other takes over.
    let (mut holder, other) = if a.holds().await { (a, b) } else { (b, a) };
    assert!(holder.holds().await && !other.holds().await);
    let runs = other.runs().await;
    holder.child.kill().unwrap();
    other.add("quiet", "orphan").await;
    other.until("runs", runs + 1, 30).await;
    assert!(other.holds().await);
    other.add("add", "after").await;
    other.until("runs", runs + 2, 5).await;
    tokio::time::sleep(SETTLE).await;
    let seen = other.look().await;
    assert_eq!(
        (&seen["runs"], &seen["waiting"]),
        (&json!(runs + 2), &json!(0))
    );
    let _ = std::fs::remove_dir_all(&dir);
    own.drop_database().await.unwrap();
}
