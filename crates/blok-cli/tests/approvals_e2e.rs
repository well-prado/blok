//! BLOK-420: a run asks a person through `@blok/approvals` on a real `blokctl dev --workers`: it
//! reminds, hands the question to somebody else when time runs out, outlives a SIGKILL while it
//! waits, and takes one answer out of eight sent at once. A question nobody answers expires.
//! Skipped without `node`.
#![allow(clippy::unwrap_used, clippy::panic)]
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use serde_json::{Value, json};

const BLOKCTL: &str = env!("CARGO_BIN_EXE_blokctl");

struct App {
    dir: PathBuf,
    port: u16,
    dev: Option<Child>,
    http: reqwest::Client,
}

impl Drop for App {
    fn drop(&mut self) {
        self.kill();
        let _ = std::fs::remove_dir_all(self.dir.parent().unwrap());
    }
}

impl App {
    fn cli(dir: &Path, args: &[&str]) {
        let out = Command::new(BLOKCTL).current_dir(dir).args(args).output();
        let out = out.unwrap();
        assert!(out.status.success(), "blokctl {args:?}: {out:?}");
    }

    fn new(label: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("blok-approvals-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        Self::cli(&root, &["init", "app", "--runtimes", "runtime.nodejs"]);
        let dir = root.join("app");
        Self::cli(&dir, &["add", "block", "@blok/mail", "--db", "resend"]);
        Self::cli(&dir, &["add", "block", "@blok/approvals", "--db", "sql"]);
        let person = |id: &str| json!([{ "id": id, "email": format!("{id}@example.com") }]);
        let asks = json!({ "name": "ask", "version": "1.0.0", "description": "Asks and keeps it.",
            "trigger": { "http": { "method": "POST", "path": "/ask",
                "body": { "type": "object", "required": ["onExpire"],
                    "properties": { "onExpire": { "type": "string" }, "next": {} } },
                "errors": { "invalid_input": 400, "not_found": 500, "still_open": 500,
                    "sql_constraint_failed": 409 } } },
            "steps": [
                { "name": "said", "node": "workflows/approvals/ask@1", "inputs": {
                    "title": "Ship it?", "approvers": person("ana"), "expiresIn": "3s",
                    "remindAfter": "1s", "onExpire": "${request.body.onExpire}",
                    "escalateTo": "${request.body.next}" } },
                { "name": "kept", "node": "db/write@1", "inputs": { "query": "keep",
                    "params": { "outcome": "${said.outcome}", "who": "${said.by}" } } }] });
        for (path, text) in [
            ("migrations/0002_kept.sql", "CREATE TABLE kept (outcome TEXT, who TEXT);".to_owned()),
            ("queries/keep.sql", "INSERT INTO kept VALUES (:outcome, :who)".to_owned()),
            ("queries/kept.sql", "SELECT outcome, who FROM kept".to_owned()),
            ("workflows/v1/ask/ask.json", asks.to_string()),
            ("workflows/v1/kept/kept.json", json!({ "name": "kept", "version": "1.0.0",
                "description": "Lists.", "trigger": { "http": { "method": "GET", "path": "/kept" } },
                "steps": [{ "name": "rows", "node": "db/query@1", "inputs": { "query": "kept" } }],
                "result": "${rows.rows}" }).to_string()),
        ] {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        Self {
            dir,
            port,
            dev: None,
            http: reqwest::Client::new(),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    async fn start(&mut self) {
        let log = std::fs::File::create(self.dir.join("dev.log")).unwrap();
        let dev = Command::new(BLOKCTL)
            .current_dir(&self.dir)
            .args(["dev", "--workers", "--port", &self.port.to_string()])
            .env("BLOK_PUBLIC_APP_URL", self.url(""))
            .stdout(Stdio::null())
            .stderr(log)
            .spawn();
        self.dev = Some(dev.unwrap());
        let up = async || self.http.get(self.url("/health")).send().await.is_ok();
        self.until("it is up", up).await;
    }

    /// SIGKILL, as a host that dies.
    fn kill(&mut self) {
        if let Some(mut dev) = self.dev.take() {
            let _ = dev.kill();
            let _ = dev.wait();
        }
    }

    async fn until(&self, what: &str, done: impl AsyncFn() -> bool) {
        for _ in 0..300 {
            if done().await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let log = std::fs::read_to_string(self.dir.join("dev.log")).unwrap_or_default();
        let (runs, kept) = (
            self.get("/__blok/api/runs?workflow=workflows/ask@1").await,
            self.get("/kept").await,
        );
        panic!("never: {what}\n{log}\n{kept}\n{runs}");
    }

    async fn get(&self, path: &str) -> String {
        let req = self
            .http
            .get(self.url(path))
            .header("authorization", "Bearer dev:root:admin");
        req.send().await.unwrap().text().await.unwrap()
    }

    /// The mails sent to `who`, oldest first, by name (`dev` writes them to a folder).
    fn mails(&self, who: &str) -> Vec<String> {
        let folder = std::fs::read_dir(self.dir.join(".blok/mail-outbox"));
        let files = folder.into_iter().flatten().flatten();
        let texts = files.map(|file| std::fs::read_to_string(file.path()).unwrap());
        texts
            .filter(|text| text.contains(&format!("{who}@example.com")))
            .collect()
    }

    async fn ask(&self, body: &Value) {
        let res = self.http.post(self.url("/ask")).json(body).send().await;
        assert_eq!(res.unwrap().status(), 202);
    }

    async fn trail(&self) -> Vec<(String, String)> {
        let csv = self.get("/approvals/history").await;
        let lines = csv.lines().skip(1).map(|line| {
            let cells: Vec<&str> = line.split(',').collect();
            (cells[4].to_owned(), cells[5].to_owned())
        });
        lines.collect()
    }
}

/// The link in a mail, as `(path, token)`.
fn link(mail: &str) -> (String, String) {
    let text = mail
        .replace("=\r\n", "")
        .replace("=\n", "")
        .replace("=3D", "=");
    let at = text.find("/approvals/").unwrap();
    let end = text[at..].find('"').unwrap();
    let (path, token) = text[at..at + end].split_once("?token=").unwrap();
    (path.to_owned(), token.to_owned())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_is_reminded_handed_over_and_answered_once_across_a_crash() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let mut app = App::new("crash");
    app.start().await;
    let next = json!([{ "id": "zoe", "email": "zoe@example.com" }]);
    app.ask(&json!({ "onExpire": "reassign", "next": next }))
        .await;
    app.until("ana is reminded", async || app.mails("ana").len() == 2)
        .await;
    app.until("zoe is asked", async || app.mails("zoe").len() == 1)
        .await;
    // The mail is there before its step is kept: a crash between the two may have sent it or not,
    // and the trail then does not say that it did.
    app.until("it is kept as sent", async || app.trail().await.len() == 5)
        .await;
    app.kill();
    app.start().await;

    let (path, token) = link(&app.mails("zoe")[0]);
    let (old, stale) = link(&app.mails("ana")[0]);
    assert_eq!(old, path);
    let answer = |token: String, decision: &'static str| {
        let form = [("token", token), ("decision", decision.to_owned())];
        let req = app.http.post(app.url(&path)).form(&form);
        async move { req.send().await.unwrap().text().await.unwrap() }
    };
    let late = answer(stale, "refuse").await;
    assert!(late.contains("This was handed to other people."), "{late}");
    // Eight clicks at once, half of them on the other button: the first one decides.
    let clicks =
        (0..8).map(|n| answer(token.clone(), if n % 2 == 0 { "approve" } else { "refuse" }));
    let pages = futures::future::join_all(clicks).await;
    let approved = pages
        .iter()
        .filter(|page| page.contains("Approved by zoe."))
        .count();
    let refused = pages
        .iter()
        .filter(|page| page.contains("Refused by zoe."))
        .count();
    assert!(
        (approved, refused) == (8, 0) || (approved, refused) == (0, 8),
        "{pages:?}"
    );
    let outcome = if approved == 8 { "approved" } else { "refused" };
    let kept = json!([{ "outcome": outcome, "who": "zoe" }]).to_string();
    app.until("the run goes on", async || app.get("/kept").await == kept)
        .await;

    let trail = app.trail().await;
    let kinds: Vec<&str> = trail.iter().map(|(kind, _)| kind.as_str()).collect();
    let expected = ["asked", "sent", "reminded", "handed_over", "sent", outcome];
    assert_eq!(kinds, expected, "{trail:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_nobody_answers_ends_by_itself() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let mut app = App::new("expires");
    app.start().await;
    app.ask(&json!({ "onExpire": "expire" })).await;
    let kept = json!([{ "outcome": "expired", "who": null }]).to_string();
    app.until("it expires", async || app.get("/kept").await == kept)
        .await;
    let (path, token) = link(&app.mails("ana")[0]);
    let page = app.get(&format!("{path}?token={token}")).await;
    assert!(page.contains("The time to answer is over."), "{page}");
    assert!(app.get(&path).await.contains("This link is not valid."));
}
