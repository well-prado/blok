//! `form` on an http trigger (BLOK-428, ADR 0080) on `blokctl serve` as a real process, spoken to
//! as a browser without JavaScript: the page, what a wrong answer shows, a form sent twice, the
//! route's own limits and sign-in, the captcha, and a flow of two steps.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::panic)]

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use reqwest::{Client, Response, redirect::Policy};
use serde_json::{Value, json};

const BLOKCTL: &str = env!("CARGO_BIN_EXE_blokctl");
const FORM: &str = "application/x-www-form-urlencoded";

fn put(dir: &Path, path: &str, text: &str) {
    let path = dir.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A workflow file with an http trigger.
fn workflow(dir: &Path, name: &str, http: Value, steps: &Value, result: &Value) {
    let mut trigger = http;
    trigger["method"] = json!("POST");
    trigger["path"] = json!(format!("/{}", name.replace("papers", "apply/:run/papers")));
    if trigger["auth"].is_null() {
        trigger["auth"] = json!({ "mode": "public" });
    }
    let wf = json!({ "name": name, "description": "A form of the test.",
        "trigger": { "http": trigger }, "steps": steps, "result": result });
    let path = format!("workflows/v1/{name}/{name}.json");
    put(dir, &path, &wf.to_string());
}

fn text_body(names: &[&str]) -> Value {
    let one = |name: &&str| {
        (
            (*name).to_owned(),
            json!({ "type": "string", "maxLength": 80 }),
        )
    };
    let fields: serde_json::Map<String, Value> = names.iter().map(one).collect();
    json!({ "type": "object", "additionalProperties": false, "required": names, "properties": fields })
}

fn project(captcha: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("blok-form-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    let made = Command::new(BLOKCTL)
        .args(["init", "--runtimes", "runtime.nodejs"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(made.status.success());
    put(
        &dir,
        "migrations/0001_contacts.sql",
        "CREATE TABLE contacts (id INTEGER PRIMARY KEY, name TEXT NOT NULL, days INTEGER NOT NULL);\n",
    );
    put(
        &dir,
        "queries/contacts/add.sql",
        "INSERT INTO contacts (name, days) VALUES (:name, :days) RETURNING id\n",
    );
    put(
        &dir,
        "nodes/v1/slow/slow.contract.json",
        &json!({ "id": "slow@1", "description": "Waits a second.", "input": { "type": "object" },
            "output": { "type": "object", "additionalProperties": false } })
        .to_string(),
    );
    put(
        &dir,
        "nodes/v1/slow/slow.mjs",
        "export default () => new Promise((done) => setTimeout(() => done({}), 1000));\n",
    );
    contact(&dir);
    let private = json!({ "body": text_body(&["name"]), "auth": { "mode": "required" },
        "form": { "title": "Members" } });
    let said = json!([{ "name": "said", "node": "data/map@1", "inputs": { "ok": true } }]);
    workflow(&dir, "members", private, &said, &json!({ "ok": true }));
    let asked = json!({ "body": text_body(&["name"]),
        "errors": { "captcha_refused": 422, "captcha_unavailable": 503 },
        "form": { "title": "Join", "captcha": { "provider": "turnstile", "siteKey": "site-1" } } });
    let checked = json!([{ "name": "person", "node": "captcha/verify@1",
        "inputs": { "token": "${request.captcha}" }, "connect": { "captcha": "captcha" } }]);
    workflow(&dir, "join", asked, &checked, &json!({ "ok": true }));
    two_steps(&dir);
    let fields = json!({ "secret": "hush", "verifyUrl": captcha });
    let connections =
        json!({ "connections": { "captcha": { "provider": "captcha", "fields": fields } } });
    put(
        &dir,
        ".blok/connections.secret.json",
        &connections.to_string(),
    );
    dir
}

fn contact(dir: &Path) {
    let body = json!({ "type": "object", "additionalProperties": false, "required": ["name", "days"],
        "properties": {
            "name": { "type": "string", "minLength": 2, "maxLength": 80 },
            "days": { "type": "integer", "minimum": 1, "maximum": 5 },
            "note": { "type": ["string", "null"] },
            "tags": { "type": "array", "items": { "type": "string", "enum": ["a", "b"] } },
            "news": { "type": "boolean" }
        } });
    let http = json!({ "body": body, "maxBodyBytes": 2000, "rateLimit": { "limit": 6, "per": "1h" },
        "form": { "title": "Contato", "lang": "pt-BR",
            "done": { "title": "Obrigado, {{name}}", "text": "Protocolo {{id}}." } } });
    let params = json!({ "name": "${request.body.name}", "days": "${request.body.days}" });
    let steps = json!([
        { "name": "slow", "node": "slow@1", "inputs": {} },
        { "name": "saved", "node": "db/write@1", "inputs": { "query": "contacts/add", "params": params } }
    ]);
    let result = json!({ "id": "${saved.rows.0.id}", "name": "${request.body.name}",
        "sent": "${request.body}" });
    workflow(dir, "contact", http, &steps, &result);
}

/// `apply` waits for the papers, which a second form sends to its run.
fn two_steps(dir: &Path) {
    let first = json!({ "body": text_body(&["name"]),
        "form": { "title": "Apply", "done": { "goTo": "/apply/{{runId}}/papers" } } });
    let steps = json!([{ "wait": { "event": "papers", "timeout": "1d" }, "name": "papers" }]);
    let result = json!({ "papers": "${papers.payload}" });
    workflow(dir, "apply", first, &steps, &result);
    let second = json!({ "body": text_body(&["link"]), "errors": { "run_not_found": 404 },
        "form": { "title": "Your papers", "done": "All set." } });
    let told = json!({ "run": "${request.params.run}", "name": "papers",
        "payload": "${request.body.link}" });
    let steps = json!([{ "name": "told", "node": "run/signal@1", "inputs": told }]);
    workflow(dir, "papers", second, &steps, &json!({ "ok": true }));
}

/// The captcha's provider: takes the answer `person`, once.
fn provider() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/siteverify", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut heard = Vec::new();
            let mut chunk = [0u8; 2048];
            while !String::from_utf8_lossy(&heard).contains("response=") {
                match stream.read(&mut chunk) {
                    Ok(n) if n > 0 => heard.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            let heard = String::from_utf8_lossy(&heard);
            let passes = heard.contains("secret=hush&response=person");
            let body = json!({ "success": passes }).to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    url
}

struct Server {
    child: Child,
    base: String,
    client: Client,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    async fn start(dir: &Path) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .unwrap()
            .port();
        let db = format!("sqlite://{}?mode=rwc", dir.join("app.sqlite").display());
        let child = Command::new(BLOKCTL)
            .arg("--cwd")
            .arg(dir)
            .args(["serve", "--host", "127.0.0.1", "--port", &port.to_string()])
            .args(["--db", &db])
            .env("BLOK_JWT_SECRET", "form-test-secret-0123456789abcdefgh")
            .env("BLOK_HTTP_ALLOW_PRIVATE", "1")
            .env_remove("DATABASE_URL")
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let client = Client::builder().no_proxy().redirect(Policy::none());
        let server = Self {
            child,
            base: format!("http://127.0.0.1:{port}"),
            client: client.build().unwrap(),
        };
        for _ in 0..300 {
            let ready = server.client.get(format!("{}/ready", server.base));
            if ready.send().await.is_ok_and(|r| r.status().is_success()) {
                return server;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("no answer");
    }

    async fn open(&self, path: &str) -> (u16, String) {
        let get = self.client.get(format!("{}{path}", self.base));
        page(get.header("accept", "text/html").send().await.unwrap()).await
    }

    /// Sends the form as a browser does.
    async fn send(&self, path: &str, body: &str) -> Response {
        let post = self.client.post(format!("{}{path}", self.base));
        let post = post
            .header("content-type", FORM)
            .header("accept", "text/html,*/*;q=0.8");
        post.body(body.to_owned()).send().await.unwrap()
    }

    async fn filled(&self, path: &str, body: &str) -> (u16, String) {
        page(self.send(path, body).await).await
    }
}

async fn page(res: Response) -> (u16, String) {
    let status = res.status().as_u16();
    let kind = res.headers()["content-type"].to_str().unwrap().to_owned();
    assert_eq!(kind, "text/html; charset=utf-8");
    assert_eq!(res.headers()["cache-control"], "no-store");
    let policy = res.headers()["content-security-policy"].to_str().unwrap();
    assert!(policy.starts_with("default-src 'none'"), "{policy}");
    (status, res.text().await.unwrap())
}

fn key(html: &str) -> &str {
    let (_, rest) = html.split_once("name=\"_form\" value=\"").unwrap();
    rest.split_once('"').unwrap().0
}

fn saved(dir: &Path) -> String {
    let count = Command::new(BLOKCTL)
        .args([
            "run",
            "db/query@1",
            "--input",
            r#"{"query":"contacts/count"}"#,
        ])
        .args(["--db"])
        .arg(format!("sqlite://{}", dir.join("app.sqlite").display()))
        .current_dir(dir)
        .output()
        .unwrap();
    String::from_utf8_lossy(&count.stdout).into_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_form_is_shown_checked_and_counted_once() {
    let dir = project("http://127.0.0.1:9/");
    put(
        &dir,
        "queries/contacts/count.sql",
        "SELECT count(*) AS n FROM contacts\n",
    );
    let server = Server::start(&dir).await;

    let (status, html) = server.open("/contact").await;
    assert_eq!(status, 200);
    assert!(html.contains("<html lang=\"pt-BR\">") && html.contains("<h1>Contato</h1>"));
    // What is required comes first; each input has its label.
    let label = |name: &str| html.find(&format!("<label for=\"f-{name}\">")).unwrap();
    assert!(label("name") < label("days") && label("days") < label("note"));
    assert!(html.contains("min=\"1\" max=\"5\""));

    // Wrong answers come back beside what the person wrote, which stays text.
    let wrong = "name=%3Cscript%3E%22&days=9&note=&_form=x";
    let (status, html) = server.filled("/contact", wrong).await;
    assert_eq!(status, 422);
    assert!(html.contains("role=\"alert\"") && html.contains("href=\"#f-days\""));
    assert!(html.contains("Precisa ser 5 ou menos."), "{html}");
    assert!(html.contains("value=\"&lt;script&gt;&quot;\"") && !html.contains("<script"));
    assert!(html.contains("aria-describedby=\"e-days\" aria-invalid=\"true\""));

    // Sent twice at once, it counts once and both see the answer.
    let form = format!("name=Ana&days=2&note=&_form={}", key(&html));
    let began = Instant::now();
    let (one, two) = tokio::join!(
        server.filled("/contact", &form),
        server.filled("/contact", &form)
    );
    assert!(began.elapsed() < Duration::from_secs(15));
    assert_eq!(one, two);
    assert_eq!(one.0, 200);
    assert!(one.1.contains("<h1>Obrigado, Ana</h1>") && one.1.contains("Protocolo 1."));
    assert!(saved(&dir).contains("\"n\": 1"), "{}", saved(&dir));

    // The same page with other answers is not taken for the first.
    let other = form.replace("Ana", "Bia");
    let (status, html) = server.filled("/contact", &other).await;
    assert_eq!(status, 422);
    assert!(html.contains("já foi enviado com outras respostas") && html.contains("value=\"Bia\""));

    // The route's limits hold: its body, then its rate (each of the five before spent one).
    let long = format!("name=Ana&days=2&note={}", "x".repeat(3000));
    let (status, html) = server.filled("/contact", &long).await;
    assert_eq!(status, 413);
    assert!(html.contains("grande demais"));
    let json = server.client.post(format!("{}/contact", server.base));
    let json = json.json(&json!({ "name": "Zé", "days": 1 })).send().await;
    let said: Value = json.unwrap().json().await.unwrap();
    assert_eq!(said["name"], "Zé", "a program gets JSON as before: {said}");
    server.filled("/contact", "name=A").await;
    let res = server.send("/contact", "name=A").await;
    assert!(res.headers().contains_key("retry-after"));
    let (status, html) = page(res).await;
    assert_eq!(status, 429);
    assert!(html.contains("Muitas tentativas"));
    // Opening the page spends none of it.
    assert_eq!(server.open("/contact").await.0, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn sign_in_captcha_and_steps_hold_behind_a_form() {
    let dir = project(&provider());
    let server = Server::start(&dir).await;

    let (status, html) = server.open("/members").await;
    assert_eq!(status, 401);
    assert!(html.contains("You need to sign in") && !html.contains("<form"));
    assert_eq!(server.filled("/members", "name=Ana").await.0, 401);

    let (_, html) = server.open("/join").await;
    assert!(html.contains("data-sitekey=\"site-1\"") && html.contains("<noscript>"));
    for (body, status) in [
        ("name=Ana", 422),
        ("name=Ana&cf-turnstile-response=robot", 422),
        ("name=Ana&cf-turnstile-response=person", 200),
    ] {
        let (got, html) = server.filled("/join", body).await;
        assert_eq!(got, status, "{body}: {html}");
        assert_eq!(html.contains("role=\"alert\""), status == 422);
    }
    // A header is no way around it.
    let join = server.client.post(format!("{}/join", server.base));
    let join = join
        .header("captcha", "person")
        .json(&json!({ "name": "Ana" }));
    assert_eq!(join.send().await.unwrap().status().as_u16(), 422);

    let first = server.send("/apply", "name=Ana").await;
    assert_eq!(first.status().as_u16(), 303);
    let next = first.headers()["location"].to_str().unwrap().to_owned();
    assert!(next.starts_with("/apply/run_") && next.ends_with("/papers"));
    assert_eq!(server.open(&next).await.0, 200);
    let (status, html) = server.filled(&next, "link=x").await;
    assert_eq!((status, html.contains("All set.")), (200, true), "{html}");
    let lost = server.filled("/apply/run_nobody/papers", "link=x").await;
    assert_eq!(lost.0, 404);
}

/// What each page of the survey asks, by the last part of its address.
const PAGES: &str = r#"export default async ({ params }) => ({
  color: { form: { title: "Which color?", fields: [{ name: "pick", label: "Yours" }], done: { goTo: "/survey/end" } },
    body: { type: "object", additionalProperties: false, required: ["pick"],
      properties: { pick: { type: "string", enum: ["red", "blue"] } } } },
  soon: { wait: true }, old: { goTo: "/survey/color" }, end: { said: { title: "All done" } }, broken: { goTo: "//evil.example" },
}[params.page] ?? (() => { throw Object.assign(new Error("There is no such page."), { code: "not_found" }); })());
"#;

fn survey(dir: &Path) {
    let input = json!({ "type": "object", "required": ["params"],
        "properties": { "params": { "type": "object" }, "query": { "type": "object" } } });
    let contract = json!({ "id": "survey/page@1", "description": "What a page of the survey asks.",
        "input": input, "errors": ["not_found"], "effects": [],
        "output": { "type": "object", "additionalProperties": false, "properties": {
            "form": { "type": "object" }, "body": { "type": "object" }, "wait": { "type": "boolean" },
            "goTo": { "type": "string" }, "said": { "type": "object" } } } });
    let node = "nodes/v1/survey/page/page";
    put(dir, &format!("{node}.contract.json"), &contract.to_string());
    put(dir, &format!("{node}.mjs"), PAGES);
    let wf = json!({ "name": "survey/take", "description": "Takes a page of the survey.",
        "trigger": { "http": { "method": "POST", "path": "/survey/:page", "auth": { "mode": "public" },
            "form": { "title": "Survey", "from": "survey/page@1" } } },
        "steps": [{ "name": "said", "node": "data/map@1", "inputs": { "pick": "${request.body.pick}" } }],
        "result": { "pick": "${said.pick}" } });
    let path = "workflows/v1/survey/take/take.json";
    put(dir, path, &wf.to_string());
}

/// The questions come from a node each time (`form.from`, BLOK-664).
#[tokio::test(flavor = "multi_thread")]
async fn a_node_says_what_a_page_asks() {
    let dir = project("http://127.0.0.1:9/");
    survey(&dir);
    let server = Server::start(&dir).await;
    let (status, html) = server.open("/survey/color").await;
    assert_eq!(status, 200);
    assert!(html.contains("<h1>Which color?</h1>") && html.contains("value=\"blue\""));
    // What is sent is checked by the same questions, whoever sends it.
    let (status, html) = server.filled("/survey/color", "pick=green").await;
    assert_eq!(status, 422);
    assert!(html.contains("Choose one of the options."), "{html}");
    let post = |page: &str, body: Value| {
        let post = server.client.post(format!("{}/survey/{page}", server.base));
        post.json(&body).send()
    };
    let refused = post("color", json!({ "pick": "green" })).await.unwrap();
    assert_eq!(refused.status().as_u16(), 422);
    let sent = server.send("/survey/color", "pick=red").await;
    assert_eq!(sent.status().as_u16(), 303);
    assert_eq!(sent.headers()["location"], "/survey/end");

    let (status, html) = server.open("/survey/end").await;
    assert!(status == 200 && html.contains("<h1>All done</h1>") && !html.contains("<form"));
    // Nothing is asked there, so nothing sent there runs the workflow.
    let (status, html) = server.filled("/survey/end", "pick=red").await;
    assert!(status == 200 && html.contains("<h1>All done</h1>"));
    let none = post("end", json!({ "pick": "red" })).await.unwrap();
    assert_eq!(none.status().as_u16(), 409);

    // A page that is not there yet opens again by itself, and gives up in the end.
    let get = |path: &str| server.client.get(format!("{}{path}", server.base)).send();
    let soon = get("/survey/soon?who=a%20b").await.unwrap();
    assert_eq!(soon.headers()["refresh"], "1; url=?_look=1&who=a%20b");
    let last = get("/survey/soon?_look=150").await.unwrap();
    assert!(!last.headers().contains_key("refresh"));
    let old = get("/survey/old").await.unwrap();
    assert_eq!(old.headers()["location"], "/survey/color");
    let (status, html) = server.open("/survey/nowhere").await;
    assert!(status == 404 && html.contains("There is no such page."));
    let (status, html) = server.open("/survey/broken").await;
    assert!(status == 500 && !html.contains("evil"), "{html}");
}
