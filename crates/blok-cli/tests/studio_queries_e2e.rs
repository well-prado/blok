//! A query written inside its block (BLOK-586), against a running `blokctl dev`: the database says
//! what is wrong with it, a try runs it before it is a file, and it is saved with its workflow.
//! `BLOK_TEST_PG` (`postgres://user@host`) runs it on Postgres too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");
const ONE: &str = "workflows/v1/clients/one/one.json";

struct App {
    child: Child,
    root: PathBuf,
    base: String,
    key: String,
    http: reqwest::Client,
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

/// A route that reads a client with the query `name`.
fn reads(path: &str, name: &str) -> Value {
    json!({
        "name": format!("{}/one", &path[1..]), "description": "Reads a client.",
        "trigger": { "http": { "method": "GET", "path": format!("{path}/:id") } },
        "steps": [{ "name": "client", "node": "db/query@1", "inputs": {
            "query": name, "params": { "id": "${request.params.id}" } } }],
        "result": "${client.rows.0}"
    })
}

impl App {
    async fn start(db: Option<&str>) -> Self {
        let nanos = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("blok-queries-{nanos}"));
        let project = r#"{ "name": "shop", "version": "1.0.0", "runtimes": {} }"#;
        write(&root, "blok.json", project);
        let tables =
            "CREATE TABLE clients (id INTEGER PRIMARY KEY, name TEXT NOT NULL, email TEXT);
            INSERT INTO clients VALUES (7, 'Bia', 'bia@example.com');";
        write(&root, "migrations/0001_clients.sql", tables);
        let query = "SELECT id, name FROM clients WHERE id = CAST(:id AS INTEGER)\n";
        write(&root, "queries/clients/one.sql", query);
        write(&root, ONE, &reads("/clients", "clients/one").to_string());
        let other = reads("/names", "clients/one").to_string();
        write(&root, "workflows/v1/names/one/one.json", &other);
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let mut dev = Command::new(BIN);
        dev.args(["dev", "--port", &port.to_string()]);
        if let Some(db) = db {
            dev.args(["--db", db]);
        }
        let log = std::fs::File::create(root.join("dev.log")).unwrap();
        let silent = dev.stdout(Stdio::null()).stderr(log);
        let mut app = Self {
            child: silent.current_dir(&root).spawn().unwrap(),
            root,
            base: format!("http://127.0.0.1:{port}"),
            key: String::new(),
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
        };
        let until = Instant::now() + Duration::from_mins(1);
        let health = format!("{}/health", app.base);
        while app.http.get(&health).send().await.is_err() {
            let log = std::fs::read_to_string(app.root.join("dev.log")).unwrap_or_default();
            let up = app.child.try_wait().unwrap().is_none() && Instant::now() < until;
            assert!(up, "the app did not start: {log}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let kept = std::fs::read_to_string(app.root.join(".blok/studio.secret.json")).unwrap();
        let kept: Value = serde_json::from_str(&kept).unwrap();
        kept["key"].as_str().unwrap().clone_into(&mut app.key);
        app
    }

    async fn ask(&self, method: &str, path: &str, body: Option<&Value>) -> (u16, Value) {
        let url = format!("{}/__blok/api/v1/{path}", self.base);
        let sent = self.http.request(method.parse().unwrap(), url);
        let mut sent = sent.header("x-blok-studio-key", &self.key);
        if let Some(body) = body {
            sent = sent.json(body);
        }
        let answer = sent.send().await.unwrap();
        let status = answer.status().as_u16();
        (status, answer.json().await.unwrap_or_default())
    }

    async fn wrong(&self, text: &str) -> Value {
        let (status, body) = self
            .ask("POST", "queries/check", Some(&json!({ "text": text })))
            .await;
        assert_eq!(status, 200, "{text}: {body}");
        body["problem"].clone()
    }

    async fn read(&self, path: &str) -> Value {
        let answer = self.http.get(format!("{}{path}", self.base)).send().await;
        answer.unwrap().json().await.unwrap_or_default()
    }
}

/// The database it runs on, `None` for the SQLite file of `dev`.
async fn a_query_is_written_tried_and_saved(db: Option<&str>) {
    let app = App::start(db).await;
    let (_, body) = app.ask("GET", "queries", None).await;
    let both = json!(["workflows/clients/one@1", "workflows/names/one@1"]);
    let one = json!({ "name": "clients/one", "file": "queries/clients/one.sql", "params": ["id"],
        "reads": ["clients"], "writes": [], "usedBy": both });
    assert_eq!(body["queries"], json!([one]));

    says_what_is_wrong(&app).await;
    let mut draft = reads("/clients", "clients/mail");
    draft["steps"][0]["inputs"]["params"] = json!({ "client": "${request.params.id}" });
    is_checked_and_tried(&app, &draft).await;
    is_kept_and_saved(&app, &draft).await;

    // The app loads the two together.
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let client = app.read("/clients/7").await;
        if client["email"] == "bia@example.com" {
            break;
        }
        assert!(Instant::now() < until, "{client}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

const MAIL: &str = "SELECT id, email FROM clients WHERE id = CAST(:client AS INTEGER)\n";

/// Not a file yet: the check knows it, and a try runs it.
async fn is_checked_and_tried(app: &App, draft: &Value) {
    let ask =
        |queries: Value| json!({ "file": ONE, "text": draft.to_string(), "queries": queries });
    let (_, body) = app.ask("POST", "check", Some(&ask(json!({})))).await;
    assert_eq!(body["problems"][0]["code"], "bad-query", "{body}");
    let queries = json!({ "clients/mail": MAIL });
    let (_, body) = app.ask("POST", "check", Some(&ask(queries.clone()))).await;
    assert_eq!(body["ok"], true, "{body}");
    let mut try_it = ask(queries);
    try_it["request"] = json!({ "params": { "id": "7" } });
    let (status, body) = app.ask("POST", "try", Some(&try_it)).await;
    assert_eq!(status, 200, "{body}");
    let rows = &body["steps"][0]["output"]["value"]["rows"];
    assert_eq!(rows, &json!([{ "id": 7, "email": "bia@example.com" }]));
    assert!(!app.root.join("queries/clients/mail.sql").exists());

    // One that others run: what it would do to them is said.
    let known = reads("/clients", "clients/one").to_string();
    let other = json!({ "file": ONE, "text": known,
        "queries": { "clients/one": "SELECT id FROM clients WHERE name = :name" } });
    let (_, body) = app.ask("POST", "check", Some(&other)).await;
    let of: Vec<_> = body["problems"].as_array().unwrap().iter().collect();
    assert!(
        of.iter().any(|p| p["workflow"] == "workflows/names/one@1"),
        "{body}"
    );
}

/// A draft keeps it, and a save writes both.
async fn is_kept_and_saved(app: &App, draft: &Value) {
    let text = MAIL;
    let (_, open) = app.ask("GET", &format!("files/{ONE}"), None).await;
    let mut save = json!({ "text": draft.to_string(), "base": open["hash"],
        "queries": { "clients/mail": { "text": text } } });
    let (status, kept) = app.ask("PUT", &format!("drafts/{ONE}"), Some(&save)).await;
    assert_eq!(status, 200, "{kept}");
    assert_eq!(kept["draft"]["queries"]["clients/mail"]["text"], text);
    save["draft"] = kept["draft"]["hash"].clone();
    let mut taken = save.clone();
    taken["queries"] = json!({ "clients/one": { "text": text } });
    let (status, body) = app.ask("PUT", &format!("files/{ONE}"), Some(&taken)).await;
    assert_eq!(
        (status, &body["error"]),
        (409, &json!("query_changed")),
        "{body}"
    );
    let mut outside = save.clone();
    outside["queries"] = json!({ "../outside": { "text": text } });
    let (status, body) = app
        .ask("PUT", &format!("files/{ONE}"), Some(&outside))
        .await;
    assert_eq!(
        (status, &body["error"]),
        (422, &json!("bad_query_name")),
        "{body}"
    );
    let (status, body) = app.ask("PUT", &format!("files/{ONE}"), Some(&save)).await;
    assert_eq!(status, 200, "{body}");
    let written = std::fs::read_to_string(app.root.join("queries/clients/mail.sql"));
    assert_eq!(written.unwrap(), text);
}

async fn says_what_is_wrong(app: &App) {
    assert_eq!(
        app.wrong("SELECT id FROM clients WHERE id = :id;").await,
        Value::Null
    );
    assert_eq!(
        app.wrong("INSERT INTO clients (id, name) VALUES (9, 'x')")
            .await,
        Value::Null
    );
    let column = app.wrong("SELECT id,\n  c.emial\nFROM clients c").await;
    let said = |of: &Value| {
        let keys = ["kind", "name", "line", "table", "suggestion"];
        keys.map(|key| of[key].clone())
    };
    let [column_, emial, line, table, meant] = said(&column);
    assert_eq!(
        json!([column_, emial, line, table, meant]),
        json!(["column", "emial", 2, "clients", "email"])
    );
    let table = app.wrong("SELECT id\nFROM\nclient").await;
    assert_eq!(
        json!(said(&table)),
        json!(["table", "client", 3, null, "clients"])
    );
    let syntax = app.wrong("SELECT id\nFORM clients").await;
    assert_eq!(
        (&syntax["kind"], &syntax["line"]),
        (&json!("syntax"), &json!(2)),
        "{syntax}"
    );
    assert_eq!(app.wrong("SELECT 1\nWHERE 1 = $1").await["kind"], "dollar");
    // The database only reads the text.
    app.wrong("SELECT 1; DELETE FROM clients").await;
    app.wrong("DELETE FROM clients").await;
    assert_eq!(app.read("/clients/7").await["name"], "Bia");
}

#[tokio::test]
async fn a_query_is_written_inside_its_block() {
    a_query_is_written_tried_and_saved(None).await;
}

#[tokio::test]
async fn a_query_is_written_inside_its_block_on_postgres() {
    let Ok(server) = std::env::var("BLOK_TEST_PG") else {
        return;
    };
    let name = format!("queries_{}", std::process::id());
    let sql = |sql: String| {
        let done = Command::new("psql")
            .args([&format!("{server}/postgres"), "-qc", &sql])
            .status();
        assert!(done.unwrap().success());
    };
    sql(format!("CREATE DATABASE {name}"));
    a_query_is_written_tried_and_saved(Some(&format!("{server}/{name}"))).await;
    sql(format!("DROP DATABASE {name} WITH (FORCE)"));
}
