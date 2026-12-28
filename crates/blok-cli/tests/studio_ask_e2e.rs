//! Asking for a workflow in words (BLOK-451) on the real `blokctl dev`, with a model of this
//! machine that answers what each test wrote: nothing is asked without a key, nothing is written
//! without the person, and no value of theirs leaves.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::{Json, Router};
use reqwest::{Client, Method};
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");
const FILE: &str = "workflows/v1/orders/tell/tell.json";
const AI_KEY: &str = "sk-of-the-person-1";

/// A model that says its lines in order, and remembers what it was told.
#[derive(Clone, Default)]
struct Model {
    lines: Arc<Mutex<Vec<(u16, Value)>>>,
    heard: Arc<Mutex<Vec<(String, Value)>>>,
}

async fn say(
    State(model): State<Model>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let key = header("x-api-key").or_else(|| header("authorization"));
    let key = key.unwrap_or_default().to_owned();
    let told = body["messages"]
        .as_array()
        .and_then(|all| all.last())
        .cloned();
    model.heard.lock().unwrap().push((key, body));
    let mut lines = model.lines.lock().unwrap();
    assert!(!lines.is_empty(), "nothing left to say to {told:?}");
    let (status, line) = lines.remove(0);
    (StatusCode::from_u16(status).unwrap(), Json(line))
}

impl Model {
    async fn start() -> (Self, String) {
        let model = Self::default();
        let routes = Router::new()
            .route("/v1/messages", axum::routing::post(say))
            .route("/v1/chat/completions", axum::routing::post(say))
            .with_state(model.clone());
        let door = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", door.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(door, routes).await });
        (model, base)
    }

    fn will(&self, lines: impl IntoIterator<Item = Value>) {
        let lines = lines.into_iter().map(|line| (200, line));
        *self.lines.lock().unwrap() = lines.collect();
        self.heard.lock().unwrap().clear();
    }

    fn heard(&self) -> Vec<(String, Value)> {
        self.heard.lock().unwrap().clone()
    }
}

/// A turn of Claude's API that calls a tool.
fn uses(tool: &str, input: &Value) -> Value {
    json!({ "stop_reason": "tool_use", "usage": { "input_tokens": 100, "output_tokens": 10 },
        "content": [{ "type": "thinking", "thinking": "", "signature": "s1" },
            { "type": "tool_use", "id": "t1", "name": tool, "input": input }] })
}

fn says(text: &str) -> Value {
    json!({ "stop_reason": "end_turn", "usage": { "input_tokens": 5, "output_tokens": 5 },
        "content": [{ "type": "text", "text": text }] })
}

struct App {
    child: Child,
    dir: PathBuf,
    root: PathBuf,
    base: String,
    key: String,
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// The workflow the person has open, with values nobody else should read.
fn open_now() -> Value {
    json!({
        "$schema": "../../../../.blok/project-workflow.schema.json",
        "name": "orders/tell",
        "trigger": { "http": { "method": "POST", "path": "/orders/tell",
            "auth": { "mode": "public" }, "errors": { "random_unavailable": 503 } } },
        "steps": [{ "name": "seen", "node": "data/map@1",
            "inputs": { "who": "ana@shop.example", "note": "Olá ${request.body.name}" } }],
        "result": { "who": "${seen.who}" }
    })
}

/// A catalog with one connector.
fn catalog(dir: &Path) {
    let contract = json!({ "id": "pinger/ping@1", "description": "Pings a host.",
        "input": { "type": "object" }, "errors": [], "effects": ["http.read"],
        "output": { "type": "object", "additionalProperties": false,
            "properties": { "pong": { "type": "boolean" } }, "required": ["pong"] } });
    let node = "connectors/dev/pinger/nodes/v1/pinger/ping/ping";
    write(dir, &format!("{node}.contract.json"), &contract.to_string());
    let about = json!({ "name": "pinger", "connections": {} });
    write(
        dir,
        "connectors/dev/pinger/connector.json",
        &about.to_string(),
    );
    let index = json!({ "connectors": [{ "name": "pinger", "version": "0.3.0", "category": "dev",
        "description": "Ping.", "path": "connectors/dev/pinger", "nodes": [contract] }],
        "recipes": [] });
    write(dir, "index.json", &index.to_string());
}

fn client() -> Client {
    Client::builder().no_proxy().build().unwrap()
}

impl App {
    async fn start(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("blok-ask-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("very-private-folder");
        catalog(&dir.join("catalog"));
        let config =
            json!({ "name": "shop", "version": "1.0.0", "runtimes": { "runtime.nodejs": {} } });
        write(&root, "blok.json", &config.to_string());
        write(&root, FILE, &open_now().to_string());
        write(
            &root,
            "queries/orders/one.sql",
            "SELECT 'sql_value' AS a WHERE 1 = :id\n",
        );
        let kept = json!({ "connections": { "team-chat": { "provider": "chat",
            "fields": { "token": "xoxb-secret" } } } });
        write(&root, ".blok/connections.secret.json", &kept.to_string());
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .unwrap()
            .port();
        let child = Command::new(BIN)
            .current_dir(&root)
            .args(["dev", "--port", &port.to_string()])
            .env("HOME", dir.join("home"))
            .env("BLOK_CATALOG", dir.join("catalog"))
            .env("BLOK_RELEASES_URL", "http://127.0.0.1:9/")
            // A key somebody has for something else is not this one.
            .env("ANTHROPIC_API_KEY", "sk-of-another-thing")
            .env("NO_PROXY", "127.0.0.1")
            .env_remove("DATABASE_URL")
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(dir.join("app.log")).unwrap())
            .spawn()
            .unwrap();
        let mut app = Self {
            child,
            base: format!("http://127.0.0.1:{port}"),
            root,
            dir,
            key: String::new(),
        };
        for _ in 0..300 {
            let ready = client().get(format!("{}/ready", app.base)).send().await;
            if ready.is_ok_and(|r| r.status().is_success()) {
                let kept = std::fs::read(app.root.join(".blok/studio.secret.json")).unwrap();
                let kept: Value = serde_json::from_slice(&kept).unwrap();
                kept["key"].as_str().unwrap().clone_into(&mut app.key);
                return app;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let log = std::fs::read_to_string(app.dir.join("app.log")).unwrap_or_default();
        panic!("no answer:\n{log}");
    }

    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> (u16, Value) {
        self.call_as(&self.key, method, path, body).await
    }

    async fn call_as(
        &self,
        key: &str,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let mut ask = client()
            .request(method, format!("{}/__blok/api/v1{path}", self.base))
            .header("x-blok-studio-key", key);
        if let Some(body) = body {
            ask = ask.json(&body);
        }
        let answer = ask.send().await.unwrap();
        let status = answer.status().as_u16();
        (status, answer.json().await.unwrap_or_default())
    }

    async fn ask(&self, words: &str) -> (u16, Value) {
        let ask = json!({ "file": FILE, "text": open_now().to_string(), "words": words });
        self.call(Method::POST, "/ask", Some(ask)).await
    }

    async fn may_ask(&self) -> bool {
        let (_, about) = self.call(Method::GET, "", None).await;
        about["can"]["ask"] == true
    }

    /// Every file of the project the person sees, to compare.
    fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut found = BTreeMap::new();
        let mut folders = vec![self.root.join("workflows"), self.root.join("nodes")];
        folders.push(self.root.join(".blok/studio"));
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    let bytes = std::fs::read(&path).unwrap();
                    found.insert(path, bytes);
                }
            }
        }
        found
    }

    async fn sign(&self, account: Value) -> (u16, Value) {
        self.call(Method::PUT, "/ai/key", Some(account)).await
    }
}

/// What the app would hold with a step more; `kept` is how the model writes the values it was
/// not shown.
fn with_a_step(kept: [&str; 2], node: &str) -> Value {
    let mut made = open_now();
    let fields = made.as_object_mut().unwrap();
    fields.remove("$schema");
    fields.insert("name".to_owned(), json!("another/name"));
    made["steps"][0]["inputs"] = json!({ "who": kept[0], "note": kept[1] });
    let steps = made["steps"].as_array_mut().unwrap();
    steps.push(json!({ "name": "number", "node": node }));
    made
}

const MARKED: [&str; 2] = ["«kept:1»", "«kept:0»${request.body.name}"];

#[tokio::test(flavor = "multi_thread")]
async fn without_a_key_nobody_asks_and_the_key_is_never_told() {
    let (model, address) = Model::start().await;
    let app = App::start("key").await;
    assert!(!app.may_ask().await);
    let (status, refused) = app.ask("add a number").await;
    assert_eq!((status, &refused["error"]), (422, &json!("no_ai_key")));
    let (_, none) = app.call(Method::GET, "/ai/key", None).await;
    assert_eq!(none, json!({ "set": false, "keptIn": "computer" }));

    let account = json!({ "provider": "anthropic", "apiKey": AI_KEY, "apiBase": address });
    let not_mine = app.call_as("wrong", Method::PUT, "/ai/key", Some(account.clone()));
    assert_eq!(not_mine.await.0, 403);
    assert!(!app.may_ask().await);

    let (status, kept) = app.sign(account).await;
    assert_eq!(status, 200, "{kept}");
    assert_eq!(kept["set"], true);
    assert!(app.may_ask().await);
    let (_, shown) = app.call(Method::GET, "/ai/key", None).await;
    assert!(!format!("{kept}{shown}").contains(AI_KEY));
    let file = app.dir.join("home/.blok/studio-ai.json");
    let mode =
        std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&file).unwrap().permissions());
    assert_eq!(mode & 0o777, 0o600);

    let ask = json!({ "file": FILE, "text": "{}", "words": "x" });
    let not_mine = app.call_as("wrong", Method::POST, "/ask", Some(ask)).await;
    assert_eq!(not_mine.0, 403);
    assert_eq!(model.heard().len(), 0);

    // Its provider refuses it, and says it back.
    let said = json!({ "error": { "message": format!("bad key {AI_KEY}") } });
    *model.lines.lock().unwrap() = vec![(401, said)];
    let (status, refused) = app.ask("add a number").await;
    assert_eq!((status, &refused["error"]), (422, &json!("ai_key_refused")));
    assert_eq!(refused["message"], "bad key [key]");

    let (_, gone) = app.call(Method::DELETE, "/ai/key", None).await;
    assert_eq!(gone, json!({ "set": false, "keptIn": "computer" }));
    assert!(!app.may_ask().await);
    assert!(!file.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_answer_is_checked_and_nothing_is_written_nor_told() {
    let (model, address) = Model::start().await;
    let app = App::start("propose").await;
    app.sign(json!({ "provider": "anthropic", "apiKey": AI_KEY, "apiBase": address }))
        .await;
    let before = app.files();

    let mut wrong = with_a_step(MARKED, "id/uuid@1");
    wrong["result"]["number"] = json!("${nobody.id}");
    let good = with_a_step(MARKED, "id/uuid@1");
    model.will([
        uses("node_contract", &json!({ "id": "id/uuid@1" })),
        uses(
            "propose",
            &json!({ "workflow": with_a_step(MARKED, "made/up@1") }),
        ),
        uses(
            "propose",
            &json!({ "workflow": with_a_step(["«kept:9»", "x"], "id/uuid@1") }),
        ),
        uses("propose", &json!({ "workflow": wrong })),
        uses("propose", &json!({ "workflow": good })),
    ]);
    let (status, answer) = app.ask("add a number to each order").await;
    assert_eq!(status, 200, "{answer}");
    let mut wanted = open_now();
    let number = json!({ "name": "number", "node": "id/uuid@1" });
    wanted["steps"].as_array_mut().unwrap().push(number);
    // The name stays the file's, and the values are the person's again.
    assert_eq!(answer["definition"], wanted);
    assert_eq!(answer["usage"], json!({ "input": 500, "output": 50 }));
    assert_eq!(app.files(), before);

    let heard = model.heard();
    assert_eq!(heard.len(), 5);
    let last = &heard[4].1;
    let told = last.to_string();
    for (key, _) in &heard {
        assert_eq!(key, AI_KEY);
    }
    for secret in [
        AI_KEY,
        "ana@shop.example",
        "Olá",
        "xoxb-secret",
        "sql_value",
        "very-private-folder",
        &app.key,
    ] {
        assert!(!told.contains(secret), "{secret} was told");
    }
    for name in [
        "add a number",
        "team-chat",
        "orders/one",
        "id/uuid@1",
        "/orders/tell",
    ] {
        assert!(told.contains(name), "{name} was not told");
    }
    // Each refusal says why, and what it wrote goes back whole.
    let messages = last["messages"].as_array().unwrap();
    let result = |at: usize| messages[at]["content"][0].clone();
    assert_eq!(result(1)["type"], "thinking");
    assert_eq!(result(2)["is_error"], false);
    assert!(result(4)["content"].as_str().unwrap().contains("made/up@1"));
    assert!(result(6)["content"].as_str().unwrap().contains("«kept:9»"));
    assert!(result(8)["content"].as_str().unwrap().contains("nobody"));
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_project_lacks_is_asked_for_and_words_alone_change_nothing() {
    let (model, address) = Model::start().await;
    let app = App::start("needs").await;
    app.sign(json!({ "provider": "anthropic", "apiKey": AI_KEY, "apiBase": address }))
        .await;

    model.will([
        uses("search_catalog", &json!({ "words": "ping" })),
        uses("bring", &json!({ "kind": "connector", "name": "made-up" })),
        uses("bring", &json!({ "kind": "connector", "name": "pinger" })),
    ]);
    let (status, answer) = app.ask("ping a host").await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(
        answer["needs"],
        json!({ "kind": "connector", "name": "pinger" })
    );
    assert!(model.heard()[1].1.to_string().contains("pinger/ping@1"));

    model.will([says("Isto não é um workflow.")]);
    let (status, answer) = app.ask("tell me a joke").await;
    assert_eq!(
        (status, &answer["error"]),
        (422, &json!("nothing_proposed"))
    );
    assert_eq!(answer["message"], "Isto não é um workflow.");

    // What it could not mend is shown, not hidden.
    let mut wrong = with_a_step(MARKED, "id/uuid@1");
    wrong["result"]["number"] = json!("${nobody.id}");
    model.will([
        uses("propose", &json!({ "workflow": wrong })),
        says("Falta o nome."),
    ]);
    let (status, answer) = app.ask("add a number").await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["problems"][0]["severity"], "error");

    model.will([json!({ "stop_reason": "refusal", "content": [] })]);
    assert_eq!(app.ask("x").await.1["error"], "ai_declined");
    model.will([json!({ "stop_reason": "max_tokens", "content": [] })]);
    assert_eq!(app.ask("x").await.1["error"], "ai_too_long");
}

/// The example the model learns from is a workflow that passes, over the other API too.
#[tokio::test(flavor = "multi_thread")]
async fn a_model_of_this_machine_writes_the_example_of_the_prompt() {
    let (model, address) = Model::start().await;
    let app = App::start("compatible").await;
    let account =
        json!({ "provider": "openai", "model": "local", "apiBase": format!("{address}/v1") });
    let (status, kept) = app.sign(account).await;
    assert_eq!(status, 200, "{kept}");

    let prompt = include_str!("../src/assistant/prompt.md");
    let example = prompt.split("```json").nth(1).unwrap();
    let example: Value = serde_json::from_str(example.split("```").next().unwrap()).unwrap();
    let called = |arguments: String| {
        json!({ "usage": { "prompt_tokens": 7, "completion_tokens": 3 },
            "choices": [{ "finish_reason": "tool_calls", "message": { "role": "assistant",
                "content": null, "tool_calls": [{ "id": "c1", "type": "function",
                    "function": { "name": "propose", "arguments": arguments } }] } }] })
    };
    model.will([
        called("{ not json".to_owned()),
        called(json!({ "workflow": example }).to_string()),
    ]);
    let (status, answer) = app.ask("receive orders").await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["problems"], json!([]));
    assert_eq!(answer["definition"]["steps"], example["steps"]);
    assert_eq!(answer["usage"], json!({ "input": 14, "output": 6 }));
    let heard = model.heard();
    assert_eq!(heard[0].0, "", "no key, no header");
    assert_eq!(heard[0].1["messages"][0]["role"], "system");
    assert_eq!(heard[1].1["messages"][3]["tool_call_id"], "c1");
}
