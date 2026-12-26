//! Studio's catalog of blocks (BLOK-438) on a real `blokctl dev`: nodes of the project, of BLOK, of
//! its blocks and of a catalog in one search, and what the project's folder says of each.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");
const PORT: u16 = 3197;

struct App {
    child: Child,
    root: PathBuf,
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn write(path: &Path, value: &Value) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_string_pretty(value).unwrap()).unwrap();
}

fn blokctl(dir: &Path, args: &[&str]) {
    let out = Command::new(BIN).current_dir(dir).args(args).output();
    let out = out.unwrap();
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "blokctl {args:?}: {text}");
}

fn contract(id: &str, description: &str) -> Value {
    let open = json!({ "type": "object" });
    json!({ "id": id, "description": description, "input": open, "output": open })
}

/// A catalog with one connector and one node of its own.
fn catalog(root: &Path) -> PathBuf {
    let mut charge = contract("pagpig/charge@1", "Charges a card.");
    charge["title"] = json!("Charge with PagPig");
    charge["connections"] = json!({ "pagpig": { "provider": "pagpig" } });
    let index = json!({
        "connectors": [{
            "name": "pagpig", "version": "0.2.0", "path": "connectors/pagpig", "category": "payments",
            "icon": "pagpig", "keywords": ["boleto"], "description": "PagPig",
            "connections": { "pagpig": { "provider": "pagpig", "fields": { "apiKey": "The secret key." } } },
            "nodes": [charge],
        }],
        "nodes": [{
            "id": "text/shout@1", "version": "0.1.0", "path": "nodes/text/shout", "keywords": [],
            "contract": contract("text/shout@1", "Puts a text in capitals."),
        }],
    });
    let dir = root.join("catalog");
    write(&dir.join("index.json"), &index);
    dir
}

fn start(root: PathBuf) -> App {
    let shop = root.join("shop");
    blokctl(&root, &["init", "shop", "--runtimes", "runtime.nodejs"]);
    blokctl(&shop, &["add", "block", "@blok/flags", "--db", "sql"]);
    let node = shop.join("nodes/v1/greet-loud");
    let mut greet = contract("shop/greet-loud@1", "Greets.");
    greet["icon"] = json!("megaphone");
    greet["connections"] = json!({ "horn": { "provider": "horn" } });
    write(&node.join("greet-loud.contract.json"), &greet);
    let handler = "export default async function execute() { return {}; }\n";
    std::fs::write(node.join("greet-loud.mjs"), handler).unwrap();
    let test = json!({ "connections": { "horn": { "key": "k" } },
        "cases": [{ "name": "it greets", "input": {}, "expect": { "output": {} } }] });
    write(&node.join("greet-loud.test.json"), &test);
    blokctl(&shop, &["test", "greet-loud"]);
    let child = Command::new(BIN)
        .current_dir(&shop)
        .args(["dev", "--port", &PORT.to_string()])
        .env("BLOK_CATALOG", catalog(&root))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    App { child, root }
}

async fn get(path: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let url = format!("http://127.0.0.1:{PORT}/__blok/api/v1{path}");
        if let Ok(answer) = reqwest::get(url).await {
            return answer.json().await.unwrap();
        }
        assert!(Instant::now() < deadline, "blokctl dev never answered");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn ids(answer: &Value) -> Vec<&str> {
    let nodes = answer["nodes"].as_array().unwrap().iter();
    nodes.map(|node| node["id"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn every_node_is_found_and_says_what_checked_it() {
    let nanos = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("blok-studio-nodes-{nanos}"));
    std::fs::create_dir_all(&root).unwrap();
    let app = start(root);
    let shop = app.root.join("shop");

    // The catalog comes a moment after the first look.
    let mut all = get("/nodes?limit=200").await;
    while all["catalog"] == "loading" {
        tokio::time::sleep(Duration::from_millis(50)).await;
        all = get("/nodes?limit=200").await;
    }
    assert_eq!(all["catalog"], "ready");

    search().await;
    sources().await;
    cards(&shop).await;
}

async fn search() {
    // By title, by keyword and by what it does, across sources.
    let found = get("/nodes?q=boleto").await;
    let mut charge = found["nodes"].as_array().unwrap().iter();
    let charge = charge.find(|n| n["id"] == "pagpig/charge@1");
    let charge = charge.unwrap();
    assert_eq!(charge["title"], "Charge with PagPig");
    assert_eq!(charge["icon"], "pagpig");
    assert_eq!(charge["category"], "payments");
    assert_eq!(charge["add"], "blokctl node add pagpig/charge@1");
    assert_eq!(charge["connections"][0]["connected"], false);
    assert_eq!(ids(&get("/nodes?q=text+capitals").await), ["text/shout@1"]);
    assert_eq!(ids(&get("/nodes?q=loud").await), ["shop/greet-loud@1"]);
    assert!(ids(&get("/nodes?q=uuid&from=builtin").await).contains(&"id/uuid@1"));
}

async fn sources() {
    let audit = get("/nodes?q=audit&from=block").await;
    let add = audit["nodes"][0]["add"].as_str().unwrap();
    assert_eq!(add, "blokctl add block @blok/audit --db sql");
    // One the project has is the project's, and is not offered again.
    let flags = get("/nodes?q=flags/evaluate").await;
    assert_eq!(ids(&flags), ["flags/evaluate@1"]);
    assert_eq!(flags["nodes"][0]["source"]["kind"], "project");
    assert_eq!(flags["nodes"][0]["uses"], 1);
    assert_eq!(get("/nodes?from=moon").await["error"], "invalid_request");
    let second = get("/nodes?from=builtin&skip=1&limit=1").await;
    assert_eq!(ids(&second), [ids(&get("/nodes?from=builtin").await)[1]]);
}

async fn cards(shop: &Path) {
    let flag = get("/nodes/flags/evaluate@1").await;
    assert_eq!(flag["facts"]["from"]["name"], "@blok/flags", "{flag}");
    assert_eq!(flag["usedBy"][0]["at"], "/steps/0");
    assert_eq!(flag["facts"]["tests"]["last"], Value::Null);
    let offered = get("/nodes/pagpig/charge@1").await;
    assert_eq!(offered["fields"]["pagpig"]["apiKey"], "The secret key.");
    assert_eq!(get("/nodes/no/such@1").await["error"], "node_not_found");

    // Its test passed, until its code changed; a connection shows once it is there.
    let greet = get("/nodes/shop/greet-loud@1").await;
    let tests = &greet["facts"]["tests"];
    assert_eq!(tests["cases"], json!(["it greets"]), "{greet}");
    assert_eq!(
        (&tests["last"]["ok"], &tests["last"]["stale"]),
        (&json!(true), &json!(false))
    );
    let handler = greet["facts"]["handler"].as_str().unwrap();
    assert_eq!(handler, "nodes/v1/greet-loud/greet-loud.mjs");
    let secret = "toot-secret";
    let field = format!("key={secret}");
    blokctl(
        shop,
        &[
            "connection",
            "add",
            "horn",
            "--name",
            "loud",
            "--field",
            &field,
        ],
    );
    std::fs::write(shop.join(handler), "export default async () => ({});\n").unwrap();
    let greet = get("/nodes/shop/greet-loud@1").await;
    assert_eq!(greet["facts"]["tests"]["last"]["stale"], true, "{greet}");
    assert_eq!(greet["connections"][0]["connected"], true, "{greet}");
    assert!(!greet.to_string().contains(secret), "{greet}");
}
