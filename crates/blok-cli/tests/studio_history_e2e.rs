//! The versions of a project (BLOK-449) on the real `blokctl`: under `dev` a workflow's come from
//! Git, compare block by block and come back as a draft; under `serve` each published project is a
//! release in the app's database, with who made it and nothing secret.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use blok_engine::SqlGateway;
use blok_engine::SqlStatement;
use blok_http::sign_jwt_hs256;
use blok_store_sql::SqlStore;
use reqwest::{Client, Method};
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");
const SECRET: &str = "history-test-secret-0123456789abcdef";
const FILE: &str = "workflows/v1/orders/create/create.json";
const ID: &str = "workflows/orders/create@1";

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

const TS: &str = r#"export default workflow({ trigger: queue("orders") }, async ({ request, step }) => {
  await step(data.map, { ship: true });
  return { done: true };
});
"#;

/// The steps of the order by name; `paid` waits for `timeout`.
fn order(steps: &[&str], timeout: &str) -> String {
    let step = |name: &&str| match *name {
        "paid" => json!({ "name": "paid", "wait": { "event": "paid", "timeout": timeout } }),
        name => json!({ "name": name, "node": "id/uuid@1" }),
    };
    let steps: Vec<Value> = steps.iter().map(step).collect();
    let http =
        json!({ "method": "POST", "path": "/orders", "errors": { "random_unavailable": 503 } });
    let workflow = json!({ "$schema": "../../../../.blok/project-workflow.schema.json",
        "name": "orders/create", "description": "Takes an order.", "version": "1.0.0",
        "trigger": { "http": http }, "steps": steps, "result": { "ok": true } });
    serde_json::to_string_pretty(&workflow).unwrap()
}

fn git(root: &Path, args: &[&str]) {
    let done = Command::new("git")
        .args([
            "-c",
            "user.name=Ana Lima",
            "-c",
            "user.email=ana@example.com",
        ])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(root)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&done.stderr);
    assert!(done.status.success(), "git {args:?}: {said}");
}

fn commit(root: &Path, message: &str) {
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "-m", message]);
}

fn project(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("blok-history-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let config =
        json!({ "name": "shop", "version": "1.4.0", "runtimes": { "runtime.nodejs": {} } });
    write(&root, "blok.json", &config.to_string());
    write(&root, ".gitignore", ".blok/\n.env\n");
    write(&root, ".env", "TOKEN=sk_env_1\n");
    write(
        &root,
        ".blok/connections.secret.json",
        r#"{"psp":{"apiKey":"sk_psp_2"}}"#,
    );
    write(&root, FILE, &order(&["order", "coupon", "paid"], "15m"));
    git(&root, &["init", "-q"]);
    commit(&root, "Orders");
    root
}

struct App {
    child: Child,
    base: String,
    key: String,
    log: PathBuf,
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn client() -> Client {
    Client::builder().no_proxy().build().unwrap()
}

impl App {
    async fn start(root: &Path, args: &[&str]) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .unwrap()
            .port();
        let log = root.join(".blok/app.log");
        let child = Command::new(BIN)
            .current_dir(root)
            .args(args)
            .args(["--port", &port.to_string()])
            .env("BLOK_JWT_SECRET", SECRET)
            .env_remove("DATABASE_URL")
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        let mut app = Self {
            child,
            base: format!("http://127.0.0.1:{port}"),
            key: String::new(),
            log,
        };
        for _ in 0..300 {
            let ready = client().get(format!("{}/ready", app.base)).send().await;
            if ready.is_ok_and(|r| r.status().is_success()) {
                let kept = std::fs::read_to_string(root.join(".blok/studio.secret.json"));
                let kept: Value =
                    serde_json::from_str(&kept.unwrap_or_default()).unwrap_or_default();
                kept["key"]
                    .as_str()
                    .unwrap_or_default()
                    .clone_into(&mut app.key);
                return app;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("no answer:\n{}", app.log());
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    async fn ask(&self, method: Method, path: &str, body: &Value) -> (u16, Value) {
        let ana = json!({ "sub": "ana", "exp": 4_102_444_800_u64, "scope": "blok:studio" });
        let req = client()
            .request(method, format!("{}/__blok/api/v1{path}", self.base))
            .bearer_auth(sign_jwt_hs256(SECRET.as_bytes(), &ana))
            .header("x-blok-studio-key", &self.key);
        let res = req.json(body).send().await.unwrap();
        let status = res.status().as_u16();
        let text = res.text().await.unwrap();
        assert!(!text.contains("sk_"), "{path} shows a secret: {text}");
        (status, serde_json::from_str(&text).unwrap_or_default())
    }

    async fn get(&self, path: &str) -> Value {
        let (status, body) = self.ask(Method::GET, path, &json!({})).await;
        assert_eq!(status, 200, "{path}: {body}\n{}", self.log());
        body
    }

    /// The releases, once there are `want`: a server writes its own after it answers.
    async fn releases(&self, want: usize) -> Value {
        for _ in 0..100 {
            let body = self.get("/releases").await;
            if body["releases"].as_array().unwrap().len() >= want {
                return body["releases"].clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("never {want} releases:\n{}", self.log());
    }
}

/// `added receipt`, `changed paid wait.timeout`.
fn said(changes: &Value) -> Vec<String> {
    let changes = changes.as_array().unwrap().iter();
    changes
        .map(|change| {
            let field = change["fields"][0]["field"].as_str().unwrap_or_default();
            let (kind, block) = (change["change"].as_str(), change["block"].as_str());
            let text = format!("{} {} {field}", kind.unwrap(), block.unwrap_or("-"));
            text.trim_end().to_owned()
        })
        .collect()
}

const CHANGED: [&str; 3] = [
    "changed paid wait.timeout",
    "added receipt",
    "removed coupon",
];

#[tokio::test]
async fn under_dev_the_versions_are_the_commits_and_one_comes_back_as_a_draft() {
    let root = project("dev");
    let first = std::fs::read_to_string(root.join(FILE)).unwrap();
    write(&root, FILE, &order(&["order", "paid", "receipt"], "30m"));
    commit(&root, "A receipt, and more time to pay");
    write(&root, "notes.md", "nothing of the workflow");
    commit(&root, "Notes");
    let app = App::start(&root, &["dev"]).await;

    let of = format!("workflow={ID}");
    let listed = app.get(&format!("/history?{of}")).await;
    assert_eq!(listed["source"], "git", "{listed:#}");
    let versions = listed["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 2, "{listed:#}");
    assert_eq!(
        (&versions[0]["version"], &versions[0]["by"]),
        (&json!("2"), &json!("Ana Lima"))
    );
    assert_eq!(versions[1]["message"], "Orders");
    assert!(!listed.to_string().contains("ana@example.com"));

    let compared = app.get(&format!("/history/compare?{of}&from=1")).await;
    assert_eq!(said(&compared["changes"]), CHANGED, "{compared:#}");
    let old = app.get(&format!("/history/version?{of}&version=1")).await;
    assert_eq!(old["text"], json!(first));

    let ask = json!({ "workflow": ID, "version": "1" });
    let (status, draft) = app.ask(Method::POST, "/history/restore", &ask).await;
    assert_eq!(status, 200, "{draft}");
    let open = app.get(&format!("/files/{FILE}")).await;
    assert_eq!(open["draft"]["text"], json!(first), "{open:#}");
    let now = std::fs::read_to_string(root.join(FILE)).unwrap();
    assert_ne!(now, first, "only the draft has the old version");

    refuses(&app, &of).await;
    drop(app);
    let _ = std::fs::remove_dir_all(&root);
}

async fn refuses(app: &App, of: &str) {
    let get = async |path: &str| app.ask(Method::GET, path, &json!({})).await;
    let (status, body) = get(&format!("/history/version?{of}&version=9")).await;
    assert_eq!((status, &body["error"]), (404, &json!("version_not_found")));
    let (status, body) = get("/releases").await;
    assert_eq!((status, &body["error"]), (404, &json!("no_releases")));
    // Nothing else of the folder comes out this way.
    for file in [".env", "workflows/../.env", "notes.md"] {
        let (status, _) = get(&format!("/history/version?workflow={file}&version=now")).await;
        assert_eq!(status, 404, "{file}");
    }
    let stranger = client()
        .post(format!("{}/__blok/api/v1/history/restore", app.base))
        .json(&json!({ "workflow": ID, "version": "1" }));
    assert_eq!(stranger.send().await.unwrap().status().as_u16(), 403);
}

#[tokio::test]
async fn under_serve_each_published_project_is_a_release() {
    let root = project("serve");
    let db = format!(
        "sqlite://{}?mode=rwc",
        root.join(".blok/app.sqlite").display()
    );
    let serve = ["serve", "--studio", "--host", "127.0.0.1", "--db", &db];
    drop({
        let app = App::start(&root, &serve).await;
        let releases = app.releases(1).await;
        assert_eq!(releases[0]["version"], "1.4.0", "{releases:#}");
        app
    });
    write(&root, FILE, &order(&["order", "paid", "receipt"], "30m"));
    write(&root, "queries/orders/list.sql", "SELECT 1 AS one");
    write(&root, "workflows/v1/orders/ship/ship.ts", TS);
    commit(&root, "A receipt, and more time to pay");
    let app = App::start(&root, &serve).await;
    let releases = app.releases(2).await;
    assert_eq!(
        (&releases[0]["number"], &releases[0]["by"]),
        (&json!(2), &json!("Ana Lima"))
    );
    let counts = json!({ "workflow": { "added": 1, "changed": 1 }, "file": { "added": 1 } });
    assert_eq!(releases[0]["changes"], counts, "{releases:#}");

    let of = format!("workflow={ID}");
    let listed = app.get(&format!("/history?{of}")).await;
    assert_eq!(listed["source"], "releases");
    assert_eq!(
        listed["versions"][0]["message"],
        "A receipt, and more time to pay"
    );
    let compared = app.get(&format!("/history/compare?{of}&from=1&to=2")).await;
    assert_eq!(said(&compared["changes"]), CHANGED, "{compared:#}");
    let compared = app.get("/releases/compare?from=1&to=2").await;
    assert_eq!(
        said(&compared["workflows"][0]["changes"]),
        CHANGED,
        "{compared:#}"
    );
    assert_eq!(compared["files"][0]["id"], "queries/orders/list.sql");
    assert_eq!(app.get("/releases/1").await["workflows"][0]["id"], ID);

    // One in TypeScript is drawn from what was kept, with no compiler.
    let ships = app.get("/releases/2").await["workflows"][1]["id"].clone();
    let path = format!(
        "/history/version?workflow={}&version=2",
        ships.as_str().unwrap()
    );
    let ship = app.get(&path).await;
    assert_eq!(
        (&ship["language"], &ship["text"]),
        (&json!("typescript"), &json!(TS))
    );
    assert_eq!(
        ship["definition"]["steps"][0]["node"], "data/map@1",
        "{ship:#}"
    );

    // It is brought back where the project is.
    let ask = json!({ "workflow": ID, "version": "1" });
    let (status, body) = app.ask(Method::POST, "/history/restore", &ask).await;
    assert_eq!((status, &body["error"]), (501, &json!("read_only")));
    drop(app);

    // The same project again is no other release; and nothing secret was kept.
    let app = App::start(&root, &serve).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(app.releases(2).await.as_array().unwrap().len(), 2);
    drop(app);
    assert!(!everything_kept(&db).await.contains("sk_"));
    let _ = std::fs::remove_dir_all(&root);
}

async fn everything_kept(db: &str) -> String {
    let store = SqlStore::connect(db).await.unwrap();
    let all = |table: &str| SqlStatement {
        sql: format!("SELECT * FROM {table}"),
        params: Vec::new(),
        expect: None,
    };
    let tables = ["blok_releases", "blok_release_items", "blok_release_parts"];
    let read = store.run(&tables.map(all)).await.unwrap();
    assert!(read.iter().all(|table| !table.rows.is_empty()));
    serde_json::to_string(&read.into_iter().map(|table| table.rows).collect::<Vec<_>>()).unwrap()
}
