//! The Studio's connections against a running `blokctl dev` (BLOK-447): a key is written without a
//! restart and never comes back, one the service refuses shows what stopped, a test finds out, and
//! a connection in use is not taken away unseen.
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");
const GOOD: &str = "sk_good_7777";
const BAD: &str = "sk_bad_8888";

/// A service that quotes the key it refuses, as some do.
async fn service() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let balance = |headers: HeaderMap| async move {
        let key = headers["x-key"].to_str().unwrap().to_owned();
        if key == GOOD {
            (StatusCode::OK, Json(json!({ "cents": 990 })))
        } else {
            let why = format!("Incorrect key provided: {key}");
            (StatusCode::UNAUTHORIZED, Json(json!({ "error": why })))
        }
    };
    let app = Router::new().route("/balance", get(balance));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

const HANDLER: &str = r"
export default async function execute(_input, ctx) {
  const { apiKey, base } = ctx.connections.psp;
  const res = await fetch(`${base}/balance`, { headers: { 'x-key': apiKey } });
  const said = await res.json();
  if (res.status === 401) throw Object.assign(new Error(said.error), { code: 'unauthorized' });
  return { cents: said.cents };
}
";

struct App {
    child: Child,
    root: PathBuf,
    base: String,
    http: reqwest::Client,
    key: String,
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn write(root: &Path, file: &str, value: &Value) {
    let path = root.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text = value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned);
    std::fs::write(path, text).unwrap();
}

fn project(root: &Path) {
    write(
        root,
        "blok.json",
        &json!({ "name": "shop", "version": "1.0.0", "runtimes": { "runtime.nodejs": {} },
            "budgets": { "psp": { "limit": 10, "per": "1h" } } }),
    );
    write(
        root,
        "nodes/v1/psp/balance/balance.contract.json",
        &json!({ "id": "psp/balance@1", "description": "Reads the balance.",
            "input": { "type": "object", "additionalProperties": false },
            "output": { "type": "object", "additionalProperties": false, "required": ["cents"],
                "properties": { "cents": { "type": "integer" } } },
            "errors": ["unauthorized"], "effects": [], "connections": { "psp": { "provider": "psp" },
                "vault": { "provider": "secret", "optional": true } } }),
    );
    write(root, "nodes/v1/psp/balance/balance.mjs", &json!(HANDLER));
    write(
        root,
        "workflows/v1/money/balance/balance.json",
        &json!({ "name": "money/balance", "version": "1.0.0", "description": "Says the balance.",
            "trigger": { "http": { "method": "GET", "path": "/balance", "errors": { "unauthorized": 502 } } },
            "steps": [{ "name": "read", "node": "psp/balance@1", "inputs": {}, "connect": { "psp": "psp", "vault": "vault" } }],
            "result": "${read}" }),
    );
    // As `blokctl add connector psp` leaves it.
    write(
        root,
        "blok.lock",
        &json!({ "version": "1", "connectors": { "psp": {
            "version": "0.1.0", "source": "a test", "integrity": format!("sha256:{}", "0".repeat(64)),
            "about": {
                "connections": { "psp": { "provider": "psp", "fields": {
                    "apiKey": "The account's key (secret).",
                    "base": "The service's address.",
                    "account": "Optional. One of several accounts."
                } } },
                "test": { "node": "psp/balance@1", "inputs": {} }
            } } } }),
    );
}

impl App {
    async fn start(port: u16) -> Self {
        Self::start_with(port, |_| {}).await
    }

    async fn start_with(port: u16, more: fn(&Path)) -> Self {
        let nanos = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("blok-connections-{port}-{nanos}"));
        project(&root);
        more(&root);
        let mut child = Command::new(BIN);
        child
            .current_dir(&root)
            .args(["dev", "--port", &port.to_string()])
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(root.join("dev.log")).unwrap());
        for name in ["DATABASE_URL", "BLOK_SECRETS_KEY", "BLOK_CONNECTIONS_JSON"] {
            child.env_remove(name);
        }
        let mut app = Self {
            child: child.spawn().unwrap(),
            root,
            base: format!("http://127.0.0.1:{port}"),
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            key: String::new(),
        };
        let deadline = Instant::now() + Duration::from_mins(1);
        loop {
            let ready = app.http.get(format!("{}/ready", app.base)).send().await;
            if ready.is_ok_and(|r| r.status().is_success()) {
                break;
            }
            let log = std::fs::read_to_string(app.root.join("dev.log")).unwrap_or_default();
            assert!(app.child.try_wait().unwrap().is_none(), "{log}");
            assert!(
                Instant::now() < deadline,
                "blokctl dev never answered: {log}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let kept = std::fs::read_to_string(app.root.join(".blok/studio.secret.json")).unwrap();
        let kept: Value = serde_json::from_str(&kept).unwrap();
        kept["key"].as_str().unwrap().clone_into(&mut app.key);
        app
    }

    async fn call(&self, method: &str, path: &str, body: Value) -> (u16, Value) {
        self.call_with(&self.key, method, path, body).await
    }

    /// No answer of the Studio ever holds a key, whatever was asked.
    async fn call_with(&self, key: &str, method: &str, path: &str, body: Value) -> (u16, Value) {
        let url = format!("{}/__blok/api/v1/connections{path}", self.base);
        let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
        let mut call = self
            .http
            .request(method, url)
            .header("x-blok-studio-key", key);
        if !body.is_null() {
            call = call.json(&body);
        }
        let res = call.send().await.unwrap();
        let status = res.status().as_u16();
        let text = res.text().await.unwrap();
        assert!(!text.contains("sk_"), "{path} shows a key: {text}");
        (status, serde_json::from_str(&text).unwrap_or_default())
    }

    async fn psp(&self) -> Value {
        let (status, body) = self.call("GET", "/psp", Value::Null).await;
        assert_eq!(status, 200, "{body}");
        body["connection"].clone()
    }

    async fn balance(&self) -> u16 {
        self.get("/balance").await
    }

    async fn get(&self, path: &str) -> u16 {
        let call = self.http.get(format!("{}{path}", self.base));
        let res = call.timeout(Duration::from_secs(20)).send().await;
        res.expect("an answer in time").status().as_u16()
    }
}

#[tokio::test]
async fn a_connection_is_written_judged_tested_and_taken_away() {
    let service = service().await;
    let app = App::start(3224).await;

    // Nobody gave it yet: who waits for it, and what to fill in.
    let row = app.psp().await;
    assert_eq!(row["state"], "missing", "{row:#}");
    assert_eq!(row["usedBy"], json!(["workflows/money/balance@1"]));
    assert_eq!(
        (&row["provider"], &row["connector"]),
        (&json!("psp"), &json!("psp"))
    );
    let asks = row["asks"].as_array().unwrap();
    let ask = |name: &str| asks.iter().find(|ask| ask["name"] == name).unwrap();
    assert_eq!(ask("apiKey")["secret"], true);
    assert_eq!(ask("apiKey")["given"], false);
    assert_eq!(ask("account")["optional"], true);
    let (status, body) = app.call("POST", "/psp/test", Value::Null).await;
    assert_eq!((status, &body["error"]), (409, &json!("no_test")), "{body}");
    // What its node can go without is not missing.
    let (status, body) = app.call("GET", "", Value::Null).await;
    let names: Vec<&str> = (body["connections"].as_array().unwrap().iter())
        .filter_map(|row| row["name"].as_str())
        .collect();
    assert_eq!((status, names), (200, vec!["psp"]), "{body}");

    // Only this dev's own Studio writes.
    let bad = json!({ "fields": { "apiKey": BAD, "base": service } });
    let (status, _) = app.call_with("guessed", "PUT", "/psp", bad.clone()).await;
    assert_eq!(status, 403);
    let (status, body) = app.call("PUT", "/psp", bad).await;
    assert_eq!((status, &body["version"]), (200, &Value::Null), "{body}");
    assert_eq!(app.psp().await["state"], "ok");

    // The service refuses the key: it shows since when, and what stopped.
    assert_eq!(app.balance().await, 502);
    let row = app.psp().await;
    assert_eq!(row["state"], "refused", "{row:#}");
    assert_eq!(row["refused"]["code"], "unauthorized");
    let stopped = &row["refused"]["stopped"][0];
    assert_eq!(stopped["workflow"], "workflows/money/balance@1", "{row:#}");
    assert_eq!(stopped["step"], "read");
    assert!(stopped["runId"].is_string());
    assert_eq!(
        (&row["budget"]["used"], &row["budget"]["limit"]),
        (&json!(1), &json!(10))
    );
    let (status, body) = app.call("POST", "/psp/test", Value::Null).await;
    assert_eq!((status, &body["ok"]), (200, &json!(false)), "{body}");
    assert_eq!(body["error"]["message"], "Incorrect key provided: [hidden]");

    // A good key, the address kept: it works at once, with no restart, and nothing is held
    // against it.
    let good = json!({ "fields": { "apiKey": GOOD }, "keep": ["base"] });
    let (status, body) = app.call("PUT", "/psp", good).await;
    assert_eq!(status, 200, "{body}");
    let row = app.psp().await;
    assert_eq!(
        (&row["state"], &row["refused"]),
        (&json!("ok"), &Value::Null)
    );
    assert_eq!(app.balance().await, 200);
    let (_, body) = app.call("POST", "/psp/test", Value::Null).await;
    assert_eq!(
        (&body["ok"], &body["error"]),
        (&json!(true), &Value::Null),
        "{body}"
    );

    // The service withdraws it, and later takes it again: the next good answer says so.
    let file = app.root.join(".blok/connections.secret.json");
    let kept = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, kept.replace(GOOD, BAD)).unwrap();
    assert_eq!(app.balance().await, 502, "a file edited by hand counts too");
    assert_eq!(app.psp().await["state"], "refused");
    std::fs::write(&file, &kept).unwrap();
    assert_eq!(app.balance().await, 200);
    assert_eq!(app.psp().await["state"], "ok");

    // Taking it away says who uses it first.
    let (status, body) = app.call("DELETE", "/psp", Value::Null).await;
    assert_eq!((status, &body["error"]), (409, &json!("in_use")), "{body}");
    assert_eq!(body["usedBy"], json!(["workflows/money/balance@1"]));
    assert_eq!(app.balance().await, 200);
    let (status, _) = app.call("DELETE", "/psp?force=true", Value::Null).await;
    assert_eq!(status, 200);
    assert_eq!(app.psp().await["state"], "missing");
    assert_eq!(app.balance().await, 500);
}

/// The balance, kept in the project's database by the node that reads it.
fn and_keeps_it(root: &Path) {
    let handler = HANDLER.replace(
        "const said",
        "await ctx.sql('INSERT INTO balances (at) VALUES ($1)', [Date.now()]);\n  const said",
    );
    write(root, "nodes/v1/psp/balance/balance.mjs", &json!(handler));
    let file = "nodes/v1/psp/balance/balance.contract.json";
    let contract = std::fs::read_to_string(root.join(file)).unwrap();
    let mut contract: Value = serde_json::from_str(&contract).unwrap();
    contract["effects"] = json!(["db", "http.read"]);
    write(root, file, &contract);
    write(
        root,
        "migrations/0001_balances.sql",
        &json!("CREATE TABLE balances (at BIGINT NOT NULL);"),
    );
}

/// What a service said of a connection is written once the step's transaction ended: before, it
/// waited for that transaction and the step for it, without end (BLOK-502).
#[tokio::test]
async fn a_step_with_a_connection_and_the_database_ends() {
    let service = service().await;
    let app = App::start_with(3248, and_keeps_it).await;
    let bad = json!({ "fields": { "apiKey": BAD, "base": service } });
    assert_eq!(app.call("PUT", "/psp", bad).await.0, 200);
    assert_eq!(app.balance().await, 502);
    assert_eq!(app.psp().await["state"], "refused");

    let file = app.root.join(".blok/connections.secret.json");
    let kept = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, kept.replace(BAD, GOOD)).unwrap();
    assert_eq!(app.balance().await, 200);
    assert_eq!(app.psp().await["state"], "ok");
}
