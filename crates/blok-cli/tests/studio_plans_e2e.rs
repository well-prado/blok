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
        r#"{ "name": "pinger", "connections": { "pinger": { "provider": "ping" } },
            "auth": { "type": "oauth2", "authorizeUrl": "https://{region:eu}.ping.example/auth",
                "tokenUrl": "https://ping.example/token", "refresh": "keeps",
                "scopes": { "*": ["who"], "pinger/ping@1": ["ping"] } } }"#,
    );
    let table = "CREATE TABLE pings (id TEXT PRIMARY KEY);\n";
    write(dir, "recipes/pings/migrations/0001_pings.sql", table);
    let keep = json!({ "name": "Keep", "version": "1.0.0", "trigger": { "cron": { "schedule": "0 5 * * *" } },
        "steps": [{ "name": "ping", "node": "pinger/ping@1" },
            { "name": "rest", "wait": { "for": "1h" } }] });
    let folder = "recipes/pings/workflows/v1/pings";
    write(dir, &format!("{folder}/keep/keep.json"), &keep.to_string());
    write(dir, &format!("{folder}/keep/keep.test.json"), "{}");
    write(
        dir,
        "recipes/odd/workflows/v1/odd/odd.json",
        "not a workflow",
    );
    let index = json!({
        "connectors": [{ "name": "pinger", "version": "0.3.0", "category": "dev",
            "description": "Ping.", "path": "connectors/dev/pinger", "nodes": [contract] }],
        "recipes": [{ "name": "pings", "version": "0.1.0", "title": "Keep pings",
            "titles": { "pt-BR": "Guardar pings" }, "description": "Keeps pings.",
            "path": "recipes/pings", "connectors": ["pinger"], "blocks": [] },
            { "name": "odd", "version": "0.1.0", "description": "Cannot be read.",
            "path": "recipes/odd", "connectors": [], "blocks": [] }]
    });
    write(dir, "index.json", &index.to_string());
}

fn client() -> Client {
    Client::builder().no_proxy().build().unwrap()
}

impl App {
    async fn start(tag: &str) -> Self {
        Self::start_as(tag, Path::new(BIN), "http://127.0.0.1:9/", |_| {}).await
    }

    /// Runs `exe` on a project `more` was done to; `releases` lists BLOK's.
    async fn start_as(tag: &str, exe: &Path, releases: &str, more: fn(&Path)) -> Self {
        let dir = std::env::temp_dir().join(format!("blok-plans-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (root, shelf) = (dir.join("app"), dir.join("catalog"));
        catalog(&shelf);
        let config =
            json!({ "name": "shop", "version": "1.0.0", "runtimes": { "runtime.nodejs": {} } });
        write(&root, "blok.json", &config.to_string());
        write(&root, ".env", "TOKEN=sk_env_1\n");
        write(&root, ".blok/app.log", "");
        more(&root);
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .unwrap()
            .port();
        let child = Command::new(exe)
            .current_dir(&root)
            .args(["dev", "--port", &port.to_string()])
            .env("BLOK_CATALOG", &shelf)
            .env("BLOK_RELEASES_URL", releases)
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
    let recipe = &shelf["recipes"][0];
    assert_eq!(recipe["has"], Value::Null);
    assert_eq!(recipe["title"], "Keep pings");
    assert_eq!(recipe["titles"]["pt-BR"], "Guardar pings");
    // Its blocks, to draw before anybody adds it (BLOK-543).
    let drawn = recipe["workflows"].as_array().unwrap();
    assert_eq!(drawn.len(), 1, "{recipe:#}");
    assert_eq!(drawn[0]["id"], "workflows/pings/keep@1");
    assert_eq!(drawn[0]["shape"], "bw");
    assert_eq!(drawn[0]["triggers"][0]["kind"], "cron");
    // A file that is no workflow draws nothing, and the rest of the catalog is still there.
    assert_eq!(shelf["recipes"][1]["workflows"], json!([]));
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
async fn an_account_is_declared_and_waits_for_its_person() {
    let app = App::start("account").await;
    let mut account = Value::Null;
    for _ in 0..100 {
        account = app.get("/catalog").await["connectors"][0]["account"].clone();
        if !account.is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let fields = json!([{ "name": "clientId", "optional": false },
        { "name": "clientSecret", "optional": false }, { "name": "region", "optional": true }]);
    assert_eq!(
        account,
        json!({ "client": "ping-app", "fields": fields }),
        "{}",
        app.log()
    );

    let given = json!({ "fields": { "clientId": "shop", "clientSecret": "s3cret_value" } });
    app.ok(Method::PUT, "/connections/ping-app", given).await;
    let ask = json!({ "do": "addAccount", "name": "ours", "connector": "pinger" });
    let plan = app.plan(ask).await;
    assert_eq!(files(&plan), ["blok.json"]);
    assert!(!plan.to_string().contains("s3cret_value"), "{plan:#}");
    let done = app.turn(&plan, "apply").await;
    assert_eq!(done["restart"], json!([]));

    // The running app has it, and says where to sign in.
    let mut state = Value::Null;
    for _ in 0..100 {
        let (status, one) = app.ask(Method::GET, "/connections/ours", json!({})).await;
        state = one;
        if status == 200 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let text = state.to_string();
    assert!(text.contains("not_connected"), "{state:#}\n{}", app.log());
    let begun = app
        .ok(Method::POST, "/connections/ours/connect", json!({}))
        .await;
    let url = begun["url"].as_str().unwrap();
    assert!(url.starts_with("https://eu.ping.example/auth?"), "{url}");
    assert!(
        url.contains("client_id=shop") && !url.contains("s3cret"),
        "{url}"
    );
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

/// A project on an old BLOK whose guide was edited where the next one changed it too.
fn old_project(root: &Path) {
    let config = json!({ "name": "shop", "version": "1.0.0", "blok": "3.0.0-beta.30",
        "runtimes": { "runtime.nodejs": {} } });
    write(root, "blok.json", &config.to_string());
    write(root, ".blok/managed-base/CLAUDE.md", "# Guide\n");
    write(root, "CLAUDE.md", "# Our own guide\n");
}

/// The releases list of a BLOK `v99.1.0` whose `blokctl` is this one behind a script.
fn releases() -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    use std::io::{Read, Write};

    let script = format!("#!/bin/sh\nexec '{BIN}' \"$@\"\n");
    let sha = Sha256::digest(&script)
        .iter()
        .fold(String::new(), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        });
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let hosts = [
        "aarch64-apple-darwin",
        "x86_64-apple-darwin",
        "aarch64-unknown-linux-gnu",
        "x86_64-unknown-linux-gnu",
    ];
    let asset =
        |name: String| json!({ "name": name, "browser_download_url": format!("{base}/{name}") });
    let assets = hosts.iter().map(|host| format!("blokctl-{host}"));
    let assets: Vec<Value> = assets
        .flat_map(|name| [asset(name.clone()), asset(name + ".sha256")])
        .collect();
    let list = json!([{ "tag_name": "v99.1.0", "assets": assets }]).to_string();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut asked = [0; 4096];
            let read = stream.read(&mut asked).unwrap();
            let asked = String::from_utf8_lossy(&asked[..read]).into_owned();
            let path = asked.split(' ').nth(1).unwrap_or_default();
            let body = match path {
                "/list" => &list,
                path if path.ends_with(".sha256") => &sha,
                _ => &script,
            };
            let length = body.len();
            let head =
                format!("HTTP/1.1 200 OK\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n");
            stream.write_all((head + body).as_bytes()).unwrap();
        }
    });
    base + "/list"
}

#[tokio::test]
async fn an_upgrade_with_two_versions_of_a_file_waits_for_a_choice() {
    let dir = std::env::temp_dir().join(format!("blok-plans-exe-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let exe = dir.join("blokctl");
    std::fs::copy(BIN, &exe).unwrap();
    let app = App::start_as("upgrade", &exe, &releases(), old_project).await;

    let plan = app.plan(json!({ "do": "upgrade" })).await;
    assert_eq!(plan["release"], "99.1.0", "{plan:#}");
    let id = plan["id"].as_str().unwrap();
    let conflicts: Vec<&Value> = plan["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["conflict"] == true)
        .collect();
    assert_eq!(conflicts.len(), 1, "{plan:#}");
    assert_eq!(conflicts[0]["file"], "CLAUDE.md");
    let guide = format!("/plans/{id}/files/CLAUDE.md");
    let two = app.get(&guide).await;
    assert_eq!(two["conflict"]["mine"], "# Our own guide\n");
    let theirs = two["conflict"]["theirs"].as_str().unwrap();
    assert!(theirs.contains("blokctl check"), "{theirs}");

    let apply = format!("/plans/{id}/apply");
    let (status, stopped) = app.ask(Method::POST, &apply, json!({})).await;
    assert_eq!((status, &stopped["error"]), (409, &json!("unresolved")));
    let kept = std::fs::read_to_string(app.root.join("CLAUDE.md")).unwrap();
    assert_eq!(kept, "# Our own guide\n", "nothing was written");

    let chosen = format!("{theirs}\nOur own rule.\n");
    let joined = app.ok(Method::PUT, &guide, json!({ "text": chosen })).await;
    assert_eq!(joined["check"]["ok"], true, "{joined:#}");
    let done = app.turn(&plan, "apply").await;
    assert_eq!(done["restart"], json!(["blok"]), "{done:#}");
    assert_eq!(done["blokctl"]["installed"], true, "{done:#}");
    assert_eq!(
        std::fs::read_to_string(app.root.join("CLAUDE.md")).unwrap(),
        chosen
    );
    let base = std::fs::read_to_string(app.root.join(".blok/managed-base/CLAUDE.md")).unwrap();
    assert_eq!(base, theirs, "what the next upgrade starts from");
    assert!(std::fs::read(&exe).unwrap().starts_with(b"#!/bin/sh"));
    let project = std::fs::read_to_string(app.root.join("blok.json")).unwrap();
    assert!(!project.contains("beta.30"), "{project}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_block_added_here_can_be_upgraded_later() {
    let app = App::start("block").await;
    let plan = app
        .plan(json!({ "do": "addBlock", "name": "@blok/queue" }))
        .await;
    assert!(
        files(&plan).iter().all(|file| !file.starts_with(".blok/")),
        "{plan:#}"
    );
    app.turn(&plan, "apply").await;
    let base = app.root.join(".blok/blocks-base/queue");
    assert!(
        base.is_dir(),
        "the copy an upgrade joins a person's edits with"
    );
    app.turn(&plan, "undo").await;
    assert!(!base.exists());
}

#[tokio::test]
async fn settings_say_where_they_come_from_and_when_they_count() {
    let app = App::start("settings").await;
    let of = |all: &Value, key: &str| {
        let mut found = all["settings"].as_array().unwrap().iter();
        found.find(|one| one["key"] == key).unwrap().clone()
    };
    let all = app.get("/settings").await;
    assert_eq!(
        (&all["database"], &all["workers"]),
        (&json!("sqlite"), &json!(false))
    );
    let keep = json!({ "key": "observability.keepValues", "value": "all", "from": "default", "editable": true, "counts": "now" });
    assert_eq!(of(&all, "observability.keepValues"), keep);

    let set =
        json!({ "retention.age": "7d", "observability.keepValues": "none", "redact": ["cpf"] });
    let plan = app.plan(json!({ "do": "settings", "set": set })).await;
    assert_eq!(files(&plan), ["blok.json"]);
    let done = app.turn(&plan, "apply").await;
    assert_eq!(done["restart"], json!([]), "{done:#}");
    let all = app.get("/settings").await;
    assert_eq!(of(&all, "retention.age")["from"], "blok.json");
    // The running app has it with no restart.
    for tried in 0.. {
        if app.get("").await["keeps"]["stepValues"] == "none" {
            break;
        }
        assert!(tried < 100, "{}", app.log());
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    for (set, code) in [
        (json!({ "retention.age": "soon" }), "invalid_settings"),
        (json!({ "defaults.timeout": "soon" }), "invalid_settings"),
        (json!({ "name": "other" }), "unknown_setting"),
    ] {
        let ask = json!({ "do": "settings", "set": set });
        let (status, body) = app.ask(Method::POST, "/plans", ask).await;
        assert_eq!((status, &body["error"]), (422, &json!(code)), "{body}");
    }
}

#[tokio::test]
async fn a_dashboard_and_an_alert_are_saved_only_when_they_can_be_read() {
    let app = App::start("dashboards").await;
    let write = |file: &str, body: Value| {
        let text = serde_json::to_string_pretty(&body).unwrap();
        json!({ "do": "write", "files": { file: { "text": text } } })
    };
    let rule = |expr: &str| json!({ "groups": [{ "name": "orders", "rules": [{ "alert": "Failing", "expr": expr }] }] });
    for (file, wrong, right) in [
        (
            "dashboards/orders.json",
            json!({ "title": "Orders" }),
            json!({ "title": "Orders", "panels": [] }),
        ),
        (
            "alerts/rules.json",
            rule("sum(("),
            rule("sum(blok_workflow_runs_total) > 3"),
        ),
    ] {
        let (status, body) = app.ask(Method::POST, "/plans", write(file, wrong)).await;
        assert_eq!(
            (status, &body["error"]),
            (422, &json!("invalid_file")),
            "{body}"
        );
        let plan = app.plan(write(file, right)).await;
        assert_eq!(plan["check"]["problems"], json!([]), "{plan:#}");
        app.turn(&plan, "apply").await;
        assert!(app.has(file));
    }
}
