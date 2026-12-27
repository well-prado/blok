//! Bringing something into the project from Studio (BLOK-446) on the real `blokctl dev`: each plan
//! says its files before one is written, applies all or nothing, and is undone. A plan the terminal
//! would refuse is refused with the terminal's own words.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use reqwest::{Client, Method};
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");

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

/// A catalog with one connector of one node, and a recipe with a table.
fn catalog(dir: &Path) {
    let contract = json!({ "id": "pinger/ping@1", "description": "Pings a host.",
        "input": { "type": "object" }, "errors": [], "effects": ["http.read"],
        "output": { "type": "object", "additionalProperties": false,
            "properties": { "pong": { "type": "boolean" } }, "required": ["pong"] } });
    let node = "connectors/dev/pinger/nodes/v1/pinger/ping/ping";
    write(dir, &format!("{node}.contract.json"), &contract.to_string());
    let handler = "export default async function execute() {\n  return { pong: true };\n}\n";
    write(dir, &format!("{node}.mjs"), handler);
    write(
        dir,
        "connectors/dev/pinger/connector.json",
        r#"{ "name": "pinger" }"#,
    );
    let table = "CREATE TABLE pings (id TEXT PRIMARY KEY);\n";
    write(dir, "recipes/pings/migrations/0001_pings.sql", table);
    let index = json!({
        "connectors": [{ "name": "pinger", "version": "0.3.0", "category": "dev",
            "description": "Ping.", "path": "connectors/dev/pinger", "nodes": [contract] }],
        "recipes": [{ "name": "pings", "version": "0.1.0", "description": "Keeps pings.",
            "path": "recipes/pings", "connectors": ["pinger"], "blocks": [] }]
    });
    write(dir, "index.json", &index.to_string());
}

fn client() -> Client {
    Client::builder().no_proxy().build().unwrap()
}

impl App {
    async fn start(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("blok-plans-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (root, shelf) = (dir.join("app"), dir.join("catalog"));
        catalog(&shelf);
        let config =
            json!({ "name": "shop", "version": "1.0.0", "runtimes": { "runtime.nodejs": {} } });
        write(&root, "blok.json", &config.to_string());
        write(&root, ".env", "TOKEN=sk_env_1\n");
        write(&root, ".blok/app.log", "");
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .unwrap()
            .port();
        let child = Command::new(BIN)
            .current_dir(&root)
            .args(["dev", "--port", &port.to_string()])
            .env("BLOK_CATALOG", &shelf)
            .env_remove("DATABASE_URL")
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(root.join(".blok/app.log")).unwrap())
            .spawn()
            .unwrap();
        let base = format!("http://127.0.0.1:{port}");
        let mut app = Self {
            child,
            dir,
            root,
            base,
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
        panic!("no answer:\n{}", app.log());
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.root.join(".blok/app.log")).unwrap_or_default()
    }

    fn has(&self, file: &str) -> bool {
        self.root.join(file).is_file()
    }

    async fn ask(&self, method: Method, path: &str, body: Value) -> (u16, Value) {
        let url = format!("{}/__blok/api/v1{path}", self.base);
        let asked = client().request(method, url).json(&body);
        let asked = asked.header("x-blok-studio-key", &self.key);
        let answer = asked.send().await.unwrap();
        let status = answer.status().as_u16();
        let text = answer.text().await.unwrap();
        (status, serde_json::from_str(&text).unwrap_or(json!(text)))
    }

    async fn ok(&self, method: Method, path: &str, body: Value) -> Value {
        let (status, body) = self.ask(method, path, body).await;
        assert_eq!(status, 200, "{path}: {body:#}\n{}", self.log());
        body
    }

    async fn get(&self, path: &str) -> Value {
        self.ok(Method::GET, path, json!({})).await
    }

    async fn plan(&self, ask: Value) -> Value {
        self.ok(Method::POST, "/plans", ask).await
    }

    async fn turn(&self, plan: &Value, what: &str) -> Value {
        let path = format!("/plans/{}/{what}", plan["id"].as_str().unwrap());
        self.ok(Method::POST, &path, json!({})).await
    }

    /// Whether the running app has the node, once the files that changed were read.
    async fn node(&self, id: &str, there: bool) {
        for _ in 0..100 {
            let (status, node) = self
                .ask(Method::GET, &format!("/nodes/{id}"), json!({}))
                .await;
            let here = status == 200 && node["source"]["kind"] == "project";
            if here == there {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("{id} there: not {there}\n{}", self.log());
    }
}

fn files(plan: &Value) -> Vec<&str> {
    let files = plan["files"].as_array().unwrap().iter();
    files.map(|file| file["file"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn a_new_node_is_seen_written_and_undone() {
    let app = App::start("node").await;
    let ask = json!({ "do": "newNode", "node": "loyalty/points@1", "runtime": "nodejs" });
    let plan = app.plan(ask.clone()).await;
    let folder = "nodes/v1/points/points";
    let contract = format!("{folder}.contract.json");
    assert_eq!(plan["state"], "waiting");
    assert!(files(&plan).contains(&contract.as_str()), "{plan:#}");
    assert!(!app.has(&contract), "a plan writes nothing");
    let id = plan["id"].as_str().unwrap();
    let file = app.get(&format!("/plans/{id}/files/{contract}")).await;
    assert_eq!(
        (&file["change"], &file["before"]),
        (&json!("added"), &Value::Null)
    );
    assert!(file["after"].as_str().unwrap().contains("loyalty/points@1"));

    app.turn(&plan, "apply").await;
    assert!(app.has(&contract));
    app.node("loyalty/points@1", true).await;
    let (status, again) = app.ask(Method::POST, "/plans", ask).await;
    assert_eq!(
        (status, &again["error"]),
        (409, &json!("node_already_exists")),
        "{again:#}"
    );

    // A person writes its code, from the file as it is now.
    let handler = app.get(&format!("/source/{folder}.mjs")).await;
    let text = format!(
        "// Points of a client.\n{}",
        handler["text"].as_str().unwrap()
    );
    let edit = |base: &Value| json!({ "do": "write", "files": { format!("{folder}.mjs"): { "text": text, "base": base } } });
    let (status, old) = app.ask(Method::POST, "/plans", edit(&json!("old"))).await;
    assert_eq!((status, &old["error"]), (409, &json!("changed")));
    let written = app.plan(edit(&handler["hash"])).await;
    assert_eq!(
        written["files"][0]["lines"],
        json!({ "added": 1, "removed": 0 })
    );
    assert_eq!(written["check"]["ok"], true, "{written:#}");
    app.turn(&written, "apply").await;

    // The first plan cannot be undone over that edit; after it, all goes, folders included.
    let undo = format!("/plans/{id}/undo");
    let (status, stopped) = app.ask(Method::POST, &undo, json!({})).await;
    assert_eq!(
        (status, &stopped["files"]),
        (409, &json!([format!("{folder}.mjs")]))
    );
    app.turn(&written, "undo").await;
    app.turn(&plan, "undo").await;
    assert!(!app.root.join("nodes").exists());
    app.node("loyalty/points@1", false).await;
    let listed = app.get("/plans").await;
    let ended: Vec<&Value> = listed["plans"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| &p["state"])
        .collect();
    assert_eq!(ended, ["undone", "undone"]);
}

#[tokio::test]
async fn a_recipe_brings_its_connector_and_says_so_first() {
    let app = App::start("recipe").await;
    // The catalog is on its way the first time.
    let mut shelf = Value::Null;
    for _ in 0..100 {
        shelf = app.get("/catalog").await;
        if shelf["catalog"] == "ready" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(shelf["connectors"][0]["name"], "pinger", "{shelf:#}");
    assert_eq!(shelf["recipes"][0]["has"], Value::Null);
    let auth = shelf["blocks"].as_array().unwrap().iter();
    assert!(
        auth.clone()
            .any(|b| b["name"] == "@blok/auth" && !b["with"].as_array().unwrap().is_empty())
    );

    let plan = app
        .plan(json!({ "do": "addRecipe", "name": "pings" }))
        .await;
    let ping = "nodes/v1/pinger/ping/ping.mjs";
    assert!(files(&plan).contains(&ping), "{plan:#}");
    let all = plan["files"].as_array().unwrap();
    let handler = all.iter().find(|f| f["file"] == ping).unwrap();
    assert_eq!(handler["from"], "pinger", "as it was published");
    app.turn(&plan, "apply").await;
    app.node("pinger/ping@1", true).await;
    let shelf = app.get("/catalog").await;
    assert_eq!(shelf["recipes"][0]["has"], "0.1.0");
    assert_eq!(shelf["connectors"][0]["has"], "0.3.0");
    // Its table is in the dev database by now.
    let undone = app.turn(&plan, "undo").await;
    assert_eq!(undone["resetDatabase"], true);
    assert!(!app.has("blok.lock"), "all of it went");
}

#[tokio::test]
async fn nothing_but_the_project_is_read_or_written() {
    let app = App::start("refused").await;
    for (ask, code) in [
        (
            json!({ "do": "addConnector", "name": "nope" }),
            "connector_not_found",
        ),
        (
            json!({ "do": "addConnector", "name": "--from" }),
            "invalid_input",
        ),
        (
            json!({ "do": "addBlock", "name": "@blok/nope" }),
            "block_not_found",
        ),
        (
            json!({ "do": "write", "files": { "../x.json": { "text": "" } } }),
            "invalid_input",
        ),
        (
            json!({ "do": "write", "files": { ".env": { "text": "" } } }),
            "invalid_input",
        ),
        (
            json!({ "do": "write", "files": { "blok.json": { "text": "" } } }),
            "not_writable",
        ),
    ] {
        let (status, body) = app.ask(Method::POST, "/plans", ask.clone()).await;
        assert!((400..500).contains(&status), "{ask}: {status} {body}");
        assert_eq!(body["error"], code, "{ask}: {body}");
    }
    assert_eq!(app.get("/plans").await["plans"], json!([]));
    for file in [
        ".env",
        ".blok/studio.secret.json",
        "../catalog/index.json",
        "nope.json",
    ] {
        let (status, body) = app
            .ask(Method::GET, &format!("/source/{file}"), json!({}))
            .await;
        assert_ne!(status, 200, "{file}: {body}");
        assert!(!body.to_string().contains("sk_"), "{body}");
    }
    // Another page of the browser has no key.
    let url = format!("{}/__blok/api/v1/plans", app.base);
    let ask = json!({ "do": "addConnector", "name": "pinger" });
    let answer = client().post(url).json(&ask).send().await.unwrap();
    assert_eq!(answer.status(), 403);
    // A language that is missing says how to install it.
    let languages = app.get("/languages").await;
    let languages = languages["languages"].as_array().unwrap();
    assert!(languages.len() > 10);
    let missing = languages.iter().filter(|l| l["ready"] == false);
    for language in missing {
        let how = language["requirements"][0]["installInstruction"]
            .as_str()
            .unwrap();
        assert_ne!(how, "", "{language}");
    }
}
