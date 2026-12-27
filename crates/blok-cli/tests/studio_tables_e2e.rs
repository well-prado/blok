//! The app's tables in Studio (BLOK-452) against a real `blokctl serve --studio`: which block and
//! which workflows each one is of, and rows only for a key that names them.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use reqwest::Client;
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");

struct Server {
    child: Child,
    base: String,
    root: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn blokctl(root: &Path) -> Command {
    let mut command = Command::new(BIN);
    command.current_dir(root);
    for name in ["DATABASE_URL", "BLOK_JWT_SECRET", "BLOK_JWT_JWKS_URL"] {
        command.env_remove(name);
    }
    command
}

const FILES: [(&str, &str); 5] = [
    (
        "blok.json",
        r#"{ "name": "shop", "version": "1.0.0", "runtimes": {} }"#,
    ),
    (
        "migrations/0001_shop.sql",
        "CREATE TABLE clients (id INTEGER PRIMARY KEY, name TEXT NOT NULL, password_hash TEXT);
         CREATE TABLE orders (id INTEGER PRIMARY KEY, client INTEGER REFERENCES clients(id), state TEXT NOT NULL);
         INSERT INTO clients VALUES (7, 'Bia', 'hash-of-bia');
         INSERT INTO orders VALUES (1, 7, 'paid'), (2, 7, 'open');",
    ),
    (
        "queries/orders/create.sql",
        "INSERT INTO orders (client, state) VALUES (:client, 'open');",
    ),
    (
        "queries/orders/list.sql",
        "SELECT o.id, c.name FROM orders o JOIN clients c ON c.id = o.client ORDER BY o.id;",
    ),
    (
        "workflows/v1/orders/create/create.json",
        r#"{
          "$schema": "../../../../.blok/project-workflow.schema.json",
          "name": "orders/create", "version": "1.0.0",
          "trigger": { "http": { "method": "POST", "path": "/orders" } },
          "steps": [
            { "name": "create", "node": "db/write@1", "inputs": { "query": "orders/create", "params": { "client": 7 } } },
            { "name": "all", "node": "db/query@1", "inputs": { "query": "orders/list" } }
          ],
          "result": { "orders": "${all.rows}" }
        }"#,
    ),
];

async fn serve() -> Server {
    let root = std::env::temp_dir().join(format!("blok-tables-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for (path, text) in FILES {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port().to_string();
    drop(free);
    let log = std::fs::File::create(root.join("serve.log")).unwrap();
    let child = blokctl(&root)
        .args(["serve", "--studio", "--host", "127.0.0.1", "--port", &port])
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let server = Server { child, base, root };
    for _ in 0..300 {
        let ready = Client::new().get(format!("{}/ready", server.base));
        if ready.send().await.is_ok_and(|r| r.status().is_success()) {
            return server;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let said = std::fs::read_to_string(server.root.join("serve.log")).unwrap_or_default();
    panic!("the server did not answer: {said}");
}

impl Server {
    fn key(&self, can: &str) -> String {
        let mut add = blokctl(&self.root);
        add.args(["studio", "keys", "add", "--name", "Ana", "--can", can]);
        let output = add.output().unwrap();
        let said = String::from_utf8(output.stdout).unwrap();
        said.lines().next().unwrap().trim().to_owned()
    }

    async fn tables(&self, path: &str, key: &str, body: Option<Value>) -> (u16, Value) {
        let url = format!("{}/__blok/api/v1/tables{path}", self.base);
        let client = Client::new();
        let request = match body {
            Some(body) => client.post(url).json(&body),
            None => client.get(url),
        };
        let answer = request.bearer_auth(key).send().await.unwrap();
        (answer.status().as_u16(), answer.json().await.unwrap())
    }
}

#[tokio::test]
async fn the_rows_open_to_a_key_that_names_them() {
    let server = serve().await;
    let looks = server.key("see,seeValues,operate,edit");
    let opens = server.key("see,seeTables");

    let (_, body) = server.tables("", &looks, None).await;
    let create = json!(["workflows/orders/create@1"]);
    let counted = |count: u32| json!({ "count": count, "sure": "exact" });
    let expected = json!([
        { "name": "clients", "block": null, "rows": counted(1), "writes": [], "reads": create },
        { "name": "orders", "block": null, "rows": counted(2), "writes": create, "reads": create },
    ]);
    assert_eq!(body["tables"], expected);

    let ask = || Some(json!({ "filters": [{ "column": "state", "op": "is", "value": "paid" }] }));
    let (status, body) = server.tables("/orders/rows", &looks, ask()).await;
    assert_eq!((status, &body["error"]), (403, &json!("forbidden")));
    let (status, body) = server.tables("/orders/rows", &opens, ask()).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["rows"][0]["cells"], json!(["1", "7", "paid"]));
    assert_eq!(body["rows"][0]["names"], json!({ "client": "Bia" }));

    let one = Some(json!({ "key": { "id": "7" } }));
    let (_, body) = server.tables("/clients/row", &opens, one).await;
    assert_eq!(body["columns"], json!(["id", "name"]));
    assert_eq!(body["links"][0]["count"], 2);
    assert!(!body.to_string().contains("hash-of-bia"), "{body}");
}
