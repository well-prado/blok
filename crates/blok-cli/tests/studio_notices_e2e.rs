//! What Studio tells and finds (BLOK-440) on the real `blokctl dev`: a connection nobody gave, a
//! newer BLOK, each gone once it is dealt with, and one search that finds the project's own.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::panic)]

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use reqwest::{Client, Method};
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");
const FILE: &str = "workflows/v1/orders/tell/tell.json";

struct App {
    child: Child,
    root: PathBuf,
    base: String,
    key: String,
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A releases list as GitHub gives it, with one that ships every `blokctl`.
fn github() -> String {
    let names = [
        "blokctl-aarch64-apple-darwin",
        "blokctl-x86_64-apple-darwin",
        "blokctl-aarch64-unknown-linux-gnu",
        "blokctl-x86_64-unknown-linux-gnu",
    ];
    let file = |name: &&str| json!({ "name": name, "browser_download_url": "http://127.0.0.1:9/" });
    let assets: Vec<Value> = names.iter().map(file).collect();
    let list = json!([{ "tag_name": "v99.1.0", "assets": assets }]).to_string();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/releases", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let _ = stream.read(&mut [0; 4096]).unwrap();
            let length = list.len();
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n"
            );
            stream.write_all((head + &list).as_bytes()).unwrap();
        }
    });
    url
}

fn client() -> Client {
    Client::builder().no_proxy().build().unwrap()
}

impl App {
    async fn start() -> Self {
        let root = std::env::temp_dir().join(format!("blok-notices-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let config =
            json!({ "name": "shop", "version": "1.0.0", "runtimes": { "runtime.nodejs": {} } });
        write(&root, "blok.json", &config.to_string());
        let tell = json!({
            "$schema": "../../../../.blok/project-workflow.schema.json",
            "name": "orders/tell", "description": "Tells the bank of an order.",
            "trigger": { "queue": { "name": "orders" } },
            "steps": [{ "name": "told", "node": "http/request@1", "connect": { "auth": "bank" },
                "inputs": { "url": "https://bank.example.com/orders", "method": "GET" } }]
        });
        write(&root, FILE, &tell.to_string());
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .unwrap()
            .port();
        write(&root, ".blok/app.log", "");
        let child = Command::new(BIN)
            .current_dir(&root)
            .args(["dev", "--port", &port.to_string()])
            .env("BLOK_RELEASES_URL", github())
            .env_remove("DATABASE_URL")
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(root.join(".blok/app.log")).unwrap())
            .spawn()
            .unwrap();
        let base = format!("http://127.0.0.1:{port}");
        let key = String::new();
        let mut app = Self {
            child,
            root,
            base,
            key,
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

    async fn ask(&self, method: Method, path: &str, body: Value) -> Value {
        let url = format!("{}/__blok/api/v1{path}", self.base);
        let asked = client().request(method, url).json(&body);
        let asked = asked.header("x-blok-studio-key", &self.key);
        let answer = asked.send().await.unwrap();
        let status = answer.status();
        let text = answer.text().await.unwrap();
        assert!(
            status.is_success(),
            "{path}: {status} {text}\n{}",
            self.log()
        );
        serde_json::from_str(&text).unwrap()
    }

    /// The notices by id, once there are `want`.
    async fn notices(&self, want: usize) -> Vec<Value> {
        let mut last = Value::Null;
        for _ in 0..100 {
            last = self.ask(Method::GET, "/notices", json!({})).await;
            let notices = last["notices"].as_array().unwrap();
            if notices.len() == want {
                return notices.clone();
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("not {want} notices: {last:#}\n{}", self.log());
    }
}

#[tokio::test]
async fn studio_tells_what_needs_a_look_until_it_is_dealt_with() {
    let app = App::start().await;
    let notices = app.notices(2).await;
    assert_eq!(notices[0]["to"], json!({ "connection": "bank" }));
    assert_eq!(notices[0]["level"], "problem");
    assert_eq!(notices[1]["to"], json!({ "blok": "99.1.0" }));

    app.ask(Method::POST, "/notices/read", json!({})).await;
    let read = app.ask(Method::GET, "/notices", json!({})).await;
    assert_eq!(read["unread"], 0, "{read:#}");

    // The search knows the connection, and what may be done here, where the project is.
    let found = app.ask(Method::GET, "/search?q=bank", json!({})).await;
    let bank = &found["connections"]["hits"][0];
    assert_eq!(
        (&bank["name"], &bank["state"]),
        (&json!("bank"), &json!("missing"))
    );
    let found = app.ask(Method::GET, "/search?q=new", json!({})).await;
    let first = &found["actions"]["hits"][0]["id"];
    assert_eq!(first, "workflow.new", "{found:#}");

    let value = json!({ "fields": { "bearer": "made-up-token" } });
    app.ask(Method::PUT, "/connections/bank", value).await;
    let left = app.notices(1).await;
    assert_eq!(left[0]["kind"], "blok");

    // A file saved with an error says so here, not only in the terminal (BLOK-588).
    let right = std::fs::read_to_string(app.root.join(FILE)).unwrap();
    write(
        &app.root,
        FILE,
        "{\n  \"name\": \"orders/tell\",\n  oops\n}",
    );
    let broken = app.notices(2).await;
    assert_eq!(broken[0]["kind"], "not_reloaded", "{broken:#?}");
    assert_eq!(broken[0]["to"]["file"], FILE, "{broken:#?}");
    assert_eq!(broken[0]["to"]["line"], 3, "{broken:#?}");
    write(&app.root, FILE, &right);
    assert_eq!(app.notices(1).await[0]["kind"], "blok");
}
