//! Streamed answers (BLOK-350, ADR 0071) on `blokctl serve` as a real process, with a JavaScript
//! and a Python node: each piece arrives while its node still works, an early failure keeps its
//! status, a late one is an event, and a caller that leaves ends the run, undone.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use blok_cli::{Cli, execute_cli};
use blok_domain::HostOs;
use blok_engine::FakeBinaryProbe;
use blok_http::live::parse_events;
use clap::Parser;
use reqwest::{Client, Response};
use serde_json::{Value, json};

/// Says its words one by one, `pauseMs` apart, and fails once it said `failAfter` of them.
const SAY_JS: &str = r#"
export default async function execute(input, ctx) {
  for (const [i, word] of input.words.entries()) {
    if (i === input.failAfter) throw Object.assign(new Error("The model is busy."), { code: "busy" });
    await ctx.write?.({ text: word });
    await new Promise((done) => setTimeout(done, input.pauseMs ?? 0));
  }
  return { text: input.words.join(" ") };
}
"#;

const SAY_PY: &str = r#"
import time

def execute(input, ctx):
    for word in input["words"]:
        if ctx.get("write"):
            ctx["write"]({"text": word})
        time.sleep((input.get("pauseMs") or 0) / 1000)
    return {"text": " ".join(input["words"])}
"#;

fn write(dir: &Path, path: &str, text: &str) {
    let path = dir.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn node(dir: &Path, name: &str, handler: &str, code: &str) {
    let contract = json!({
        "id": format!("{name}@1"), "description": "Says words one by one.",
        "input": { "type": "object", "additionalProperties": false, "required": ["words"], "properties": {
            "words": { "type": "array", "items": { "type": "string" } },
            "pauseMs": { "type": ["integer", "null"] }, "failAfter": { "type": ["integer", "null"] } } },
        "output": { "type": "object", "additionalProperties": false, "required": ["text"],
            "properties": { "text": { "type": "string" } } },
        "writes": { "type": "object", "additionalProperties": false, "required": ["text"],
            "properties": { "text": { "type": "string" } } },
        "errors": ["busy"], "errorMeanings": { "busy": "The model takes no more now." }, "effects": ["http"]
    });
    let verb = name.split('/').next_back().unwrap();
    let base = format!("nodes/v1/{name}/{verb}");
    write(dir, &format!("{base}.contract.json"), &contract.to_string());
    write(dir, &format!("nodes/v1/{name}/{handler}"), code);
    let test = json!({ "node": format!("{name}@1"), "cases": [
        { "name": "pieces", "input": { "words": ["a", "b"] },
          "expect": { "written": [{ "text": "a" }, { "text": "b" }], "output": { "text": "a b" } } },
        { "name": "nobody listens", "input": { "words": ["a"] }, "expect": { "output": { "text": "a" } } }
    ] });
    write(dir, &format!("{base}.test.json"), &test.to_string());
}

fn workflow(dir: &Path, name: &str, mut wf: Value) {
    wf["$schema"] = json!("../../../../.blok/project-workflow.schema.json");
    wf["name"] = json!(name);
    wf["description"] = json!("A route of the streamed answers test.");
    let verb = name.split('/').next_back().unwrap();
    let path = format!("workflows/v1/{name}/{verb}.json");
    write(dir, &path, &wf.to_string());
}

fn trigger(path: &str, stream: &Value) -> Value {
    json!({ "http": { "method": "POST", "path": path, "stream": stream, "errors": { "busy": 429, "invalid_input": 400 },
        "body": { "type": "object", "properties": {
            "words": { "type": "array", "items": { "type": "string" } },
            "pauseMs": { "type": "integer" }, "failAfter": { "type": "integer" } } } } })
}

fn said(node: &str, stream: &Value) -> Value {
    json!({ "name": "said", "node": node, "retries": 0, "stream": stream, "inputs": {
        "words": "${request.body.words}", "pauseMs": "${request.body.pauseMs}", "failAfter": "${request.body.failAfter}" } })
}

async fn project() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-streamed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("bun", "1.4.5");
    let runtimes = "runtime.bun,runtime.nodejs,runtime.python3";
    let cli = Cli::parse_from(["blokctl", "init", ".", "--runtimes", runtimes]);
    execute_cli(cli, &dir, &probe).await.unwrap();
    write(
        &dir,
        "migrations/0001_notes.sql",
        "CREATE TABLE notes (what TEXT NOT NULL);",
    );
    write(
        &dir,
        "queries/notes/add.sql",
        "INSERT INTO notes (what) VALUES (:what)",
    );
    write(&dir, "queries/notes/all.sql", "SELECT what FROM notes");
    node(&dir, "ai/say", "say.mjs", SAY_JS);
    node(&dir, "ai/tell", "tell.py", SAY_PY);
    let note = |name: &str, what: &str| {
        json!({ "name": name, "node": "db/write@1",
            "inputs": { "query": "notes/add", "params": { "what": what } } })
    };
    let mut asked = note("asked", "asked");
    asked["undo"] = json!([note("undone", "undone")]);
    let mut say = said(
        "ai/say@1",
        &json!({ "data": { "t": "${chunk.text}" }, "event": "delta" }),
    );
    say["onError"] = json!([note("why", "${error.code}")]);
    workflow(
        &dir,
        "answers/ask",
        json!({
            "trigger": trigger("/ask", &json!({})),
            "steps": [asked, say],
            "result": { "events": [{ "event": "done", "data": "${said.text}" }] },
            "response": { "headers": { "x-words": "${request.body.words.0}" } }
        }),
    );
    tells(&dir);
    dir
}

fn tells(dir: &Path) {
    // A workflow of its own does the talking; the route opens the stream before it, and sends lines.
    workflow(
        dir,
        "answers/think",
        json!({ "steps": [said("ai/tell@1", &json!({ "data": "${chunk.text}" }))], "result": { "text": "${said.text}" } }),
    );
    let mut called = said(
        "workflows/answers/think@1",
        &json!({ "data": { "word": "${chunk}" } }),
    );
    called.as_object_mut().unwrap().remove("retries");
    workflow(
        dir,
        "answers/tell",
        json!({
            "trigger": trigger("/tell", &json!({ "as": "ndjson" })),
            "steps": [
                { "name": "hello", "node": "answer/write@1", "inputs": { "data": "thinking" }, "stream": {} }, called
            ],
            "result": { "events": [] }
        }),
    );
    workflow(
        dir,
        "notes/list",
        json!({
            "trigger": { "http": { "method": "GET", "path": "/notes" } },
            "steps": [{ "name": "all", "node": "db/query@1", "inputs": { "query": "notes/all" } }],
            "result": "${all.rows}"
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
    async fn start(dir: &Path) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .unwrap()
            .port();
        let log = dir.join("serve.log");
        let child = Command::new(env!("CARGO_BIN_EXE_blokctl"))
            .arg("--cwd")
            .arg(dir)
            .args(["serve", "--host", "127.0.0.1", "--port", &port.to_string()])
            .args(["--db", &format!("sqlite://{}/app.db", dir.display())])
            .env("BLOK_JWT_SECRET", "streamed-test-secret-0123456789abcdef")
            .env_remove("DATABASE_URL")
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        let base = format!("http://127.0.0.1:{port}");
        let server = Self { child, base, log };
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

    async fn post(&self, path: &str, body: &Value) -> Response {
        let sent = client().post(format!("{}{path}", self.base)).json(body);
        sent.send().await.unwrap()
    }

    async fn notes(&self) -> Vec<String> {
        let res = client().get(format!("{}/notes", self.base)).send().await;
        let rows: Vec<Value> = res.unwrap().json().await.unwrap();
        let what = |row: &Value| row["what"].as_str().unwrap().to_owned();
        rows.iter().map(what).collect()
    }
}

fn client() -> Client {
    Client::builder().no_proxy().build().unwrap()
}

fn delta(text: &str) -> Value {
    json!({ "event": "delta", "data": { "t": text } })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_arrives_while_its_node_still_works() {
    let dir = project().await;
    let probe = FakeBinaryProbe::new(HostOs::MacOs);
    for command in ["check", "test"] {
        let cli = Cli::parse_from(["blokctl", command]);
        let said = execute_cli(cli, &dir, &probe).await;
        said.unwrap_or_else(|err| panic!("{command}: {}\n{:?}", err.message, err.extra));
    }
    let server = Server::start(&dir).await;

    pieces_come_one_by_one(&server).await;
    a_called_workflow_answers_in_lines(&server).await;
    failures_before_and_after_the_first_piece(&server).await;
    a_caller_that_leaves_ends_the_run(&server).await;
    let _ = std::fs::remove_dir_all(&dir);
}

async fn pieces_come_one_by_one(server: &Server) {
    let body = json!({ "words": ["one", "two", "three"], "pauseMs": 400 });
    let start = Instant::now();
    let mut res = server.post("/ask", &body).await;
    assert_eq!(res.status(), 200, "{}", server.log());
    assert_eq!(res.headers()["content-type"], "text/event-stream");
    assert_eq!(res.headers()["x-words"], "one");
    let first = res.chunk().await.unwrap().unwrap();
    let took = start.elapsed();
    let mut text = String::from_utf8(first.to_vec()).unwrap();
    assert_eq!(parse_events(&text), [delta("one")]);
    while let Some(bytes) = res.chunk().await.unwrap() {
        text.push_str(std::str::from_utf8(&bytes).unwrap());
    }
    let done = json!({ "event": "done", "data": "one two three" });
    let want = [delta("one"), delta("two"), delta("three"), done];
    assert_eq!(parse_events(&text), want);
    // The first piece came long before the node was done.
    let whole = start.elapsed();
    assert!(
        whole >= took + Duration::from_millis(750),
        "{took:?}, {whole:?}"
    );
}

async fn a_called_workflow_answers_in_lines(server: &Server) {
    let res = server.post("/tell", &json!({ "words": ["a", "b"] })).await;
    assert_eq!(res.headers()["content-type"], "application/x-ndjson");
    let text = res.text().await.unwrap();
    assert_eq!(text, "\"thinking\"\n{\"word\":\"a\"}\n{\"word\":\"b\"}\n");
}

async fn failures_before_and_after_the_first_piece(server: &Server) {
    let early = json!({ "words": ["a"], "failAfter": 0 });
    let res = server.post("/ask", &early).await;
    assert_eq!(res.status(), 429);
    assert_eq!(res.json::<Value>().await.unwrap()["error"], "busy");
    let late = json!({ "words": ["a", "b"], "failAfter": 1 });
    let res = server.post("/ask", &late).await;
    assert_eq!(res.status(), 200);
    let events = parse_events(&res.text().await.unwrap());
    assert_eq!(events[0], delta("a"));
    assert_eq!(events[1]["event"], "error");
    assert_eq!(events[1]["data"]["error"], "busy");
    assert_eq!(events.len(), 2);
}

async fn a_caller_that_leaves_ends_the_run(server: &Server) {
    let before = server.notes().await.len();
    let words: Vec<String> = (0..600).map(|n| n.to_string()).collect();
    let mut res = server
        .post("/ask", &json!({ "words": words, "pauseMs": 100 }))
        .await;
    res.chunk().await.unwrap().unwrap();
    drop(res);
    for _ in 0..100 {
        let notes = server.notes().await;
        if notes.len() >= before + 3 {
            assert_eq!(notes[before..], ["asked", "client_closed", "undone"]);
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{:?}\n{}", server.notes().await, server.log());
}
