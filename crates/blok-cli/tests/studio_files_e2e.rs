//! Studio edits the workflow files of a running `blokctl dev` (BLOK-442): one field changes one
//! field, two windows never undo each other, and a moved workflow takes its callers along.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");
const HELLO: &str = "workflows/v1/shop/hello/hello.json";
const CALLER: &str = "workflows/v1/shop/caller/caller.json";
const HELLO_TEXT: &str = r#"{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "shop/hello",   "description": "Says hello.",
  "trigger": { "http": { "method": "POST", "path": "/hello" } },
  "steps": [
    { "name": "say", "node": "data/map@1", "inputs": { "text": "h\u00e9" } }
  ],
  "result": { "text": "${say.text}" }
}
"#;
const CALLER_TEXT: &str = r#"{
  "name": "shop/caller", "description": "Calls hello.",
  "trigger": { "http": { "method": "POST", "path": "/caller" } },
  "steps": [{ "name": "call",  "node": "workflows/shop/hello@1", "inputs": {} }],
  "result": { "text": "${call.text}" }
}
"#;

struct App {
    child: Option<Child>,
    root: PathBuf,
    base: String,
    http: reqwest::Client,
    key: String,
}

impl Drop for App {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

impl App {
    async fn start(command: &str, port: u16) -> Self {
        let nanos = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("blok-files-{port}-{nanos}"));
        write(
            &root,
            "blok.json",
            r#"{ "name": "shop", "version": "1.0.0", "runtimes": {}, "verifyAllow": { "workflows/shop/hello@1": ["no-undo"] } }"#,
        );
        write(&root, HELLO, HELLO_TEXT);
        write(&root, CALLER, CALLER_TEXT);
        write(
            &root,
            "workflows/v1/shop/hello/hello.test.json",
            r#"{ "cases": [] }"#,
        );
        let child = Command::new(BIN)
            .current_dir(&root)
            .args([command, "--port", &port.to_string()])
            .env("BLOK_JWT_SECRET", "a-secret-of-thirty-two-bytes-or-more")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://127.0.0.1:{port}");
        let mut app = Self {
            child: Some(child),
            root,
            base,
            http,
            key: String::new(),
        };
        let until = Instant::now() + Duration::from_secs(60);
        while app
            .http
            .get(format!("{}/health", app.base))
            .send()
            .await
            .is_err()
        {
            assert!(Instant::now() < until, "the app did not start");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let kept = std::fs::read_to_string(app.root.join(".blok/studio.secret.json"));
        if let Ok(kept) = kept {
            let kept: Value = serde_json::from_str(&kept).unwrap();
            kept["key"].as_str().unwrap().clone_into(&mut app.key);
        }
        app
    }

    async fn ask(&self, method: &str, path: &str, body: Option<&Value>) -> (u16, Value) {
        let method = method.parse::<reqwest::Method>().unwrap();
        let url = format!("{}/__blok/api/v1/{path}", self.base);
        let url = url.trim_end_matches('/').to_owned();
        let mut request = self.http.request(method, url);
        if let Some(body) = body {
            request = request.json(body);
        }
        let answer = request.header("x-blok-studio-key", &self.key).send().await;
        let answer = answer.unwrap();
        let status = answer.status().as_u16();
        (status, answer.json().await.unwrap_or_default())
    }

    async fn get(&self, path: &str) -> Value {
        let (status, body) = self.ask("GET", path, None).await;
        assert_eq!(status, 200, "{path}: {body:#}");
        body
    }

    async fn send(&self, method: &str, path: &str, body: Value) -> Value {
        let (status, answer) = self.ask(method, path, Some(&body)).await;
        assert_eq!(status, 200, "{path}: {answer:#}");
        answer
    }

    async fn refused(&self, method: &str, path: &str, body: Value) -> (u16, String) {
        let (status, answer) = self.ask(method, path, Some(&body)).await;
        (
            status,
            answer["error"].as_str().unwrap_or_default().to_owned(),
        )
    }

    fn text(&self, file: &str) -> String {
        std::fs::read_to_string(self.root.join(file)).unwrap()
    }

    /// What the app answers at `route`, once it is `text`.
    async fn until_says(&self, route: &str, text: &str) {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let request = self.http.post(format!("{}{route}", self.base));
            let answer = request.json(&json!({})).send().await.unwrap();
            let body: Value = answer.json().await.unwrap_or_default();
            if body["text"] == text {
                return;
            }
            assert!(Instant::now() < until, "{route} says {body}, not {text}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// The file as a browser holds it, with `text` as what the step says.
fn saying(file: &Value, text: &str) -> String {
    let mut doc: Value = serde_json::from_str(file["text"].as_str().unwrap()).unwrap();
    doc["steps"][0]["inputs"]["text"] = json!(text);
    doc.to_string()
}

fn names(answer: &Value, action: &str) -> Vec<String> {
    let changes = answer["changes"].as_array().unwrap().iter();
    let mine = changes.filter(|change| change["action"] == action);
    mine.map(|c| c["file"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_field_is_saved_alone_and_two_windows_keep_their_work() {
    let app = App::start("dev", 3201).await;
    let hello = format!("files/{HELLO}");
    let opened = app.get(&hello).await;
    assert_eq!(opened["text"], HELLO_TEXT);
    assert_eq!(app.get("").await["can"]["edit"], true);

    // Without the key of this `dev` nothing is written.
    let other = json!({ "text": saying(&opened, "no"), "base": opened["hash"] });
    let keyless = app.http.put(format!("{}/__blok/api/v1/{hello}", app.base));
    let refused = keyless.json(&other).send().await.unwrap();
    assert_eq!(refused.status(), 403);
    let as_is = json!({ "text": opened["text"], "base": opened["hash"] });
    app.send("PUT", &hello, as_is).await;
    assert_eq!(app.text(HELLO), HELLO_TEXT);

    let save = json!({ "text": saying(&opened, "hi"), "base": opened["hash"] });
    let saved = app.send("PUT", &hello, save.clone()).await;
    assert_eq!(app.text(HELLO), HELLO_TEXT.replace("h\\u00e9", "hi"));
    app.until_says("/hello", "hi").await;

    // The second window still has the first text.
    let late = app.refused("PUT", &hello, save).await;
    assert_eq!(late, (409, "file_changed".to_owned()));

    let draft = format!("drafts/{HELLO}");
    let mine = json!({ "text": saying(&opened, "mine"), "base": saved["hash"] });
    let kept = app.send("PUT", &draft, mine.clone()).await;
    assert_eq!(kept["draft"]["fileChanged"], false);
    let theirs = app.refused("PUT", &draft, mine).await;
    assert_eq!(theirs, (409, "draft_changed".to_owned()));
    let over = json!({ "text": saying(&opened, "over"), "base": saved["hash"] });
    let over = app.refused("PUT", &hello, over).await;
    assert_eq!(over, (409, "draft_changed".to_owned()));

    // Somebody's editor changes the file: the draft stays, and says so.
    write(&app.root, HELLO, HELLO_TEXT);
    let opened = app.get(&hello).await;
    assert_eq!(opened["draft"]["fileChanged"], true);
    assert_eq!(app.get("drafts").await["drafts"][0]["fileChanged"], true);
    let publish = json!({ "text": opened["draft"]["text"], "base": opened["hash"], "draft": opened["draft"]["hash"] });
    let saved = app.send("PUT", &hello, publish).await;
    assert_eq!(saved["draft"], Value::Null);
    assert_eq!(app.text(HELLO), HELLO_TEXT.replace("h\\u00e9", "mine"));
}

#[tokio::test]
async fn a_moved_workflow_takes_its_callers_along() {
    let app = App::start("dev", 3202).await;
    let to = "workflows/v1/greet/greet.json";
    let drawing = json!({ "blocks": { "/steps/0": [10, 20] } });
    app.send("PUT", &format!("layout/{HELLO}"), drawing.clone())
        .await;
    let moving = json!({ "action": "move", "file": HELLO, "to": to });
    let mut dry = moving.clone();
    dry["dryRun"] = json!(true);
    let plan = app.send("POST", "changes", dry).await;
    assert_eq!(plan["done"], false);
    assert_eq!(app.text(HELLO), HELLO_TEXT);

    let done = app.send("POST", "changes", moving.clone()).await;
    assert_eq!(done["changes"], plan["changes"]);
    assert_eq!(names(&done, "edit"), ["blok.json", CALLER]);
    let expected = HELLO_TEXT
        .replace("../../../../.blok", "../../../.blok")
        .replace("shop/hello", "greet");
    assert_eq!(app.text(to), expected);
    assert!(
        app.root
            .join("workflows/v1/greet/greet.test.json")
            .is_file()
    );
    assert!(!app.root.join("workflows/v1/shop/hello").exists());
    let caller = CALLER_TEXT.replace("workflows/shop/hello@1", "workflows/greet@1");
    assert_eq!(app.text(CALLER), caller);
    assert!(app.text("blok.json").contains("\"workflows/greet@1\""));
    let layout = app.get(&format!("layout/{to}")).await;
    assert_eq!(layout["layout"], drawing);
    app.until_says("/caller", "hé").await;
    let again = app.refused("POST", "changes", moving).await;
    assert_eq!(again, (404, "file_not_found".to_owned()));

    // A copy is a draft: two workflows on one route would stop the app.
    let copy = json!({ "action": "copy", "file": to, "to": "workflows/v1/bye/bye.json" });
    app.send("POST", "changes", copy).await;
    assert!(!app.root.join("workflows/v1/bye").exists());
    let bye = app.get("files/workflows/v1/bye/bye.json").await;
    assert!(bye["draft"]["text"].as_str().unwrap().contains("\"bye\""));

    let delete = json!({ "action": "delete", "file": to });
    let used = app.refused("POST", "changes", delete).await;
    assert_eq!(used, (409, "in_use".to_owned()));
    let delete = json!({ "action": "delete", "file": CALLER });
    let gone = app.send("POST", "changes", delete).await;
    let trash = gone["trash"].as_str().unwrap();
    assert_eq!(app.text(&format!("{trash}/{CALLER}")), caller);
    assert!(!app.root.join(CALLER).exists());
}

#[tokio::test]
async fn a_new_workflow_runs_and_no_other_file_is_written() {
    let app = App::start("dev", 3203).await;
    let new = "files/workflows/v1/shop/new/new.json";
    let text = r#"{"name":"shop/new","description":"New.","trigger":{"http":{"method":"POST","path":"/new"}},"steps":[{"name":"say","node":"data/map@1","inputs":{"text":"new"}}],"result":{"text":"${say.text}"}}"#;
    let made = app.send("PUT", new, json!({ "text": text })).await;
    let made = made["text"].as_str().unwrap().to_owned();
    assert!(
        made.starts_with("{\n  \"$schema\": \"../../../../.blok/"),
        "{made}"
    );
    assert!(made.contains("\n  \"trigger\": { \"http\": {"), "{made}");
    app.until_says("/new", "new").await;
    let twice = app.refused("PUT", new, json!({ "text": text })).await;
    assert_eq!(twice, (409, "file_changed".to_owned()));
    let broken = app.refused("PUT", "files/workflows/v1/x.json", json!({ "text": "{" }));
    assert_eq!(broken.await.0, 422);
    for outside in [
        "blok.json",
        "nodes/a.json",
        "workflows/.hidden/a.json",
        "workflows/v1/a.ts",
        "workflows/a.test.json",
        "workflows/%2e%2e/blok.json",
    ] {
        let (status, _) = app
            .refused("PUT", &format!("files/{outside}"), json!({ "text": "{}" }))
            .await;
        assert!(status == 422 || status == 404, "{outside}: {status}");
    }
    assert!(!app.root.join("nodes").exists() && app.text("blok.json").contains("shop"));
}

/// What runs in production gets there through Git.
#[tokio::test]
async fn a_server_edits_nothing() {
    let app = App::start("serve", 3204).await;
    assert_eq!(app.key, "");
    let answer = app
        .http
        .get(format!("{}/__blok/api/v1/files/{HELLO}", app.base));
    let status = answer.send().await.unwrap().status();
    assert_ne!(status, 200);
    assert_eq!(app.text(HELLO), HELLO_TEXT);
}
