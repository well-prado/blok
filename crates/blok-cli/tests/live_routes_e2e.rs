//! Live routes (BLOK-269, ADR 0064) on `blokctl serve` as a real process: a stream and a long poll
//! that move when a channel speaks, a client that leaves, waits that hold no database connection,
//! and a SIGTERM. The workflows look again by themselves only after an hour, so what arrives came
//! from a notice. On SQLite; on Postgres too, over two replicas, with `BLOK_TEST_POSTGRES_URL`.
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
use reqwest::{Client, Response};
use serde_json::{Value, json};

const SECRET: &str = "live-test-secret-0123456789abcdef";

fn write(dir: &Path, path: &str, text: &str) {
    let path = dir.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn workflow(dir: &Path, name: &str, mut wf: Value) {
    wf["$schema"] = json!("../../../../.blok/project-workflow.schema.json");
    wf["name"] = json!(name);
    wf["description"] = json!("A route of the live test.");
    let verb = name.split('/').next_back().unwrap();
    write(
        dir,
        &format!("workflows/v1/{name}/{verb}.json"),
        &wf.to_string(),
    );
}

async fn project(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-live-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("bun", "1.4.5");
    let cli = Cli::parse_from(["blokctl", "init", ".", "--runtimes", "runtime.bun"]);
    execute_cli(cli, &dir, &probe).await.unwrap();
    write(
        &dir,
        "migrations/0001_steps.sql",
        "CREATE TABLE steps (id BIGINT PRIMARY KEY, run TEXT NOT NULL, body TEXT NOT NULL);
         CREATE TABLE followed (run TEXT PRIMARY KEY, times BIGINT NOT NULL);",
    );
    write(
        &dir,
        "queries/steps/follow.sql",
        "INSERT INTO followed (run, times) VALUES (:run, 1)
         ON CONFLICT (run) DO UPDATE SET times = followed.times + 1 RETURNING times",
    );
    write(
        &dir,
        "queries/steps/add.sql",
        "INSERT INTO steps (id, run, body) SELECT COALESCE(MAX(id), 0) + 1, :run, :body FROM steps",
    );
    write(
        &dir,
        "queries/steps/after.sql",
        "SELECT CAST(id AS TEXT) AS id, body AS data, 'step' AS event FROM steps
         WHERE run = :run AND id > CAST(COALESCE(:after, '0') AS BIGINT) ORDER BY steps.id LIMIT 2",
    );
    let look = |after: &str| {
        json!([{ "name": "found", "node": "db/query@1", "inputs": { "query": "steps/after",
            "params": { "run": "${request.params.run}", "after": after } } }])
    };
    write_workflows(&dir);
    streams(&dir, &look("${request.live.cursor}"));
    polls(&dir, &look("${request.query.after}"));
    dir
}

fn write_workflows(dir: &Path) {
    let add = json!([
        { "name": "added", "node": "db/write@1", "inputs": { "query": "steps/add",
            "params": { "run": "${request.params.run}", "body": "${request.body.text}" } } },
        { "name": "told", "node": "realtime/publish@1", "inputs": { "channel": "run:${request.params.run}" } }
    ]);
    workflow(
        dir,
        "steps/add",
        json!({
            "trigger": { "http": { "method": "POST", "path": "/runs/:run/steps", "errors": { "invalid_input": 400 }, "body": {
                "type": "object", "required": ["text"], "properties": { "text": { "type": "string" } } } } },
            "steps": [{ "transaction": "write", "steps": add }], "result": { "ok": true }
        }),
    );
}

fn streams(dir: &Path, look: &Value) {
    workflow(
        dir,
        "steps/stream",
        json!({
            "trigger": { "http": { "method": "GET", "path": "/runs/:run/stream", "live": {
                "on": ["run:${request.params.run}"], "every": "1h", "timeout": "1m" } } },
            "steps": look, "result": { "events": "${found.rows}" }
        }),
    );
    for (verb, done) in [("tail", false), ("all", true)] {
        workflow(
            dir,
            &format!("steps/{verb}"),
            json!({
                "trigger": { "http": { "method": "GET", "path": format!("/runs/:run/{verb}"), "live": {
                    "on": ["run:${request.params.run}"], "timeout": "1s", "cutUnlessDone": true } } },
                "steps": look, "result": { "events": "${found.rows}", "done": done }
            }),
        );
    }
}

fn polls(dir: &Path, look: &Value) {
    // Marks the run as followed, once per request (`db/touch@1`), and answers how often it was.
    workflow(
        dir,
        "steps/mark",
        json!({
            "trigger": { "http": { "method": "GET", "path": "/runs/:run/mark", "live": {
                "on": ["run:${request.params.run}"], "as": "answer", "every": "1s", "timeout": "3s" } } },
            "steps": [{ "name": "marked", "node": "db/touch@1", "if": "${request.live.look} == 1",
                "inputs": { "query": "steps/follow", "params": { "run": "${request.params.run}" } } }],
            "result": { "look": "${request.live.look}" },
            "response": { "wait": "${request.live.look} < 3" }
        }),
    );
    workflow(
        dir,
        "steps/poll",
        json!({
            "trigger": { "http": { "method": "GET", "path": "/runs/:run/poll", "live": {
                "on": ["run:${request.params.run}"], "as": "answer", "every": "1h", "timeout": "3s" } } },
            "steps": look, "result": "${found.rows}",
            "response": {
                "wait": "${request.query.live} == \"true\" && ${found.rows.0} == null",
                "headers": { "x-last": "${request.live.last}", "x-look": "${request.live.look}" }
            }
        }),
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
            .args(["serve", "--host", "127.0.0.1", "--port", &port.to_string()])
            .args(["--db", db])
            .env("BLOK_JWT_SECRET", SECRET)
            .env("BLOK_DB_POOL_MAX", "2")
            .env_remove("DATABASE_URL")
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

    async fn add(&self, run: &str, text: &str) {
        let url = format!("{}/runs/{run}/steps", self.base);
        let sent = client().post(url).json(&json!({ "text": text })).send();
        let sent = sent.await.unwrap();
        assert_eq!(sent.status(), 200, "{}", self.log());
    }

    async fn stream(&self, run: &str, last_id: Option<&str>) -> Stream {
        let mut get = client().get(format!("{}/runs/{run}/stream", self.base));
        if let Some(id) = last_id {
            get = get.header("last-event-id", id);
        }
        let res = get.send().await.unwrap();
        assert_eq!(res.status(), 200, "{}", self.log());
        assert_eq!(res.headers()["content-type"], "text/event-stream");
        assert!(!res.headers().contains_key("content-length"));
        Stream(res, String::new())
    }

    async fn poll(&self, run: &str, query: &str) -> (Value, String, Duration) {
        let start = Instant::now();
        let url = format!("{}/runs/{run}/poll?{query}", self.base);
        let res = client().get(url).send().await.unwrap();
        assert_eq!(res.status(), 200, "{}", self.log());
        let last = res.headers()["x-last"].to_str().unwrap().to_owned();
        (res.json().await.unwrap(), last, start.elapsed())
    }

    /// How many requests and sockets listen to `channel` here.
    async fn listeners(&self, channel: &str) -> u64 {
        let claims = json!({ "sub": "ops", "exp": 4_102_444_800_u64, "scope": "blok:studio" });
        let token = sign_jwt_hs256(SECRET.as_bytes(), &claims);
        let url = format!("{}/__blok/realtime/channels", self.base);
        let res = client().get(url).bearer_auth(token).send().await.unwrap();
        let all: Value = res.json().await.unwrap();
        let rooms = all.as_array().or_else(|| all["channels"].as_array());
        let rooms = rooms.unwrap_or_else(|| panic!("{all}"));
        let room = rooms.iter().find(|room| room["channel"] == channel);
        room.map_or(0, |room| room["subscribers"].as_u64().unwrap())
    }

    async fn until_listeners(&self, channel: &str, want: u64) {
        let mut now = 0;
        for _ in 0..200 {
            now = self.listeners(channel).await;
            if now == want {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{now} listen to {channel}, not {want}\n{}", self.log());
    }

    fn signal(&self, signal: &str) {
        let pid = self.child.id().to_string();
        let sent = Command::new("kill").args([signal, &pid]).status().unwrap();
        assert!(sent.success());
    }
}

fn client() -> Client {
    Client::builder().no_proxy().build().unwrap()
}

struct Stream(Response, String);

impl Stream {
    /// Reads on until the stream holds `n` events.
    async fn events(&mut self, n: usize) -> Vec<Value> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let events = blok_http::live::parse_events(&self.1);
            if events.len() >= n {
                return events;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match tokio::time::timeout(left, self.0.chunk()).await {
                Ok(Ok(Some(bytes))) => self.1.push_str(&String::from_utf8_lossy(&bytes)),
                other => panic!("{n} events wanted, then {other:?}: {}", self.1),
            }
        }
    }

    /// Whether it ends cleanly within `secs`.
    async fn ends(&mut self, secs: u64) -> bool {
        let rest = async { while let Ok(Some(_)) = self.0.chunk().await {} };
        tokio::time::timeout(Duration::from_secs(secs), rest)
            .await
            .is_ok()
    }
}

fn step(id: &str, data: &str) -> Value {
    json!({ "id": id, "event": "step", "data": data })
}

/// Everything a client of a live route relies on. `writer` is another replica on Postgres.
async fn holds(reader: &mut Server, writer: &Server) {
    // More than one look finds at once (LIMIT 2) comes without waiting for a notice.
    for text in ["one", "two", "three"] {
        writer.add("a", text).await;
    }
    let mut stream = reader.stream("a", None).await;
    let seen = stream.events(3).await;
    assert_eq!(
        seen,
        [step("1", "one"), step("2", "two"), step("3", "three")]
    );
    writer.add("a", "four").await;
    assert_eq!(stream.events(4).await[3], step("4", "four"));
    // Another run's channel is not this one's.
    writer.add("b", "other").await;
    let mut back = reader.stream("a", Some("3")).await;
    assert_eq!(back.events(1).await, [step("4", "four")]);

    long_poll(reader, writer).await;
    forgets_who_left(reader, stream, back).await;
    belongs_to_the_app(reader).await;
    ends_clean_only_when_done(reader).await;
    stops(reader, writer).await;
}

async fn long_poll(reader: &Server, writer: &Server) {
    let (rows, last, took) = reader.poll("p", "after=0").await;
    assert_eq!((rows, last.as_str()), (json!([]), "false"));
    assert!(took < Duration::from_secs(1), "{took:?}");
    // 60 wait on a pool of 2 connections: they hold none, so a write gets one at once.
    let waiting: Vec<_> = (0..60)
        .map(|_| reader.poll("p", "after=0&live=true"))
        .collect();
    let waiting = futures::future::join_all(waiting);
    let write = async {
        reader.until_listeners("run:p", 60).await;
        writer.add("p", "here").await;
    };
    let (answers, ()) = tokio::join!(waiting, write);
    for (rows, last, took) in answers {
        assert_eq!(rows[0]["data"], "here");
        assert_eq!(last, "false");
        assert!(took < Duration::from_millis(2_900), "{took:?}");
    }
    let (rows, last, took) = reader.poll("quiet", "live=true").await;
    assert_eq!((rows, last.as_str()), (json!([]), "true"));
    assert!(took >= Duration::from_secs(3), "{took:?}");
}

/// SIGTERM: the stream ends, the poll answers, and the process is gone soon after.
async fn stops(reader: &mut Server, writer: &Server) {
    writer.add("z", "last").await;
    let mut stream = reader.stream("z", None).await;
    stream.events(1).await;
    let server = &*reader;
    let poll = server.poll("y", "live=true");
    let term = async {
        server.until_listeners("run:y", 1).await;
        server.signal("-TERM");
    };
    let ((rows, last, took), ()) = tokio::join!(poll, term);
    assert_eq!((rows, last.as_str()), (json!([]), "true"));
    assert!(took < Duration::from_millis(2_900), "{took:?}");
    assert!(stream.ends(3).await, "the stream outlived the server");
    drop(stream);
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Some(status) = reader.child.try_wait().unwrap() {
            assert!(status.success(), "{status}: {}", reader.log());
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("still running:\n{}", reader.log());
}

#[tokio::test(flavor = "multi_thread")]
async fn live_routes_answer_as_their_channel_speaks() {
    let dir = project("sqlite").await;
    let db = format!("sqlite://{}?mode=rwc", dir.join("app.sqlite").display());
    let mut one = Server::start(&dir, &db, "one").await;
    // The writer is the same server: SQLite has one process.
    let same = Server {
        child: Command::new("true").spawn().unwrap(),
        base: one.base.clone(),
        log: one.log.clone(),
    };
    holds(&mut one, &same).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn on_postgres_a_write_on_another_replica_is_heard() {
    let Ok(admin) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        eprintln!("skipped: no BLOK_TEST_POSTGRES_URL");
        return;
    };
    let name = format!("blok_live_{}", std::process::id());
    let own = blok_store_sql::ScratchDatabase::create(&admin, &name)
        .await
        .unwrap();
    let dir = project("pg").await;
    let mut reader = Server::start(&dir, own.url(), "reader").await;
    let writer = Server::start(&dir, own.url(), "writer").await;
    // LISTEN starts right after boot.
    tokio::time::sleep(Duration::from_millis(500)).await;
    holds(&mut reader, &writer).await;
    let _ = std::fs::remove_dir_all(&dir);
    own.drop_database().await.unwrap();
}

async fn belongs_to_the_app(reader: &Server) {
    // The route's channels are the app's own, and a look may mark what it follows.
    let base = &reader.base;
    let status = async |path: &str| {
        let ana = json!({ "sub": "ana", "exp": 4_102_444_800_u64 });
        let ana = sign_jwt_hs256(SECRET.as_bytes(), &ana);
        let get = client().get(format!("{base}{path}")).bearer_auth(ana);
        let res = get.send().await.unwrap();
        res.status().as_u16()
    };
    assert_eq!(status("/__blok/realtime/presence/run:a").await, 403);
    assert_eq!(status("/__blok/realtime/presence/lobby").await, 200);
    let marked = client().get(format!("{base}/runs/m/mark")).send().await;
    let marked: Value = marked.unwrap().json().await.unwrap();
    assert_eq!(marked, json!({ "look": 3 }), "{}", reader.log());
}

async fn ends_clean_only_when_done(reader: &Server) {
    let base = &reader.base;
    // Only the end the workflow said is a clean one (BLOK-300).
    let whole = async |verb: &str| {
        let get = client().get(format!("{base}/runs/a/{verb}"));
        let body = get.send().await.unwrap().bytes().await;
        body.is_ok_and(|body| body.starts_with(b"id: 1"))
    };
    assert!(whole("all").await);
    assert!(!whole("tail").await);
}

async fn forgets_who_left(reader: &Server, stream: Stream, back: Stream) {
    // A client that leaves is no longer waited for, streaming or polling.
    reader.until_listeners("run:a", 2).await;
    drop(stream);
    reader.until_listeners("run:a", 1).await;
    drop(back);
    reader.until_listeners("run:a", 0).await;
    let gone = client().get(format!("{}/runs/gone/poll?live=true", reader.base));
    let gone = tokio::spawn(gone.send());
    reader.until_listeners("run:gone", 1).await;
    gone.abort();
    reader.until_listeners("run:gone", 0).await;
}
