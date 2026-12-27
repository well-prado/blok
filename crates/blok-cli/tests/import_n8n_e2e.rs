//! `blokctl import n8n` (BLOK-426): common workflows are imported into a new app, pass
//! `blokctl check`, and then answer and call the outside services exactly as a real n8n did with
//! the same requests (`fixtures/import_n8n/expected/answers.json`, recorded once; see the README
//! there). Those that need Nodes of the catalog, or a package, run with `BLOK_TEST_CATALOG`.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

const FAKE: &str = "http://127.0.0.1:18888";
/// These need the catalog or a package of npm.
const OUTSIDE: &[&str] = &[
    "08-dates-and-texts",
    "10-feed-to-telegram",
    "12-triage-with-ai",
    "23-delivery-dates",
    "35-shoe-sizes",
];

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/import_n8n")
}

fn fresh_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-n8n-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn blokctl(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_blokctl"))
        .arg("--cwd")
        .arg(dir)
        .args(args)
        .output()
        .unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = blokctl(dir, args);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let wrong = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}\n{text}\n{wrong}");
    text
}

// ------------------------------------------------------------------ the outside services

type Calls = Arc<Mutex<Vec<Value>>>;

/// The services the workflows call: each call is kept, and answered always the same way.
async fn fake() -> (String, Calls) {
    let calls = Calls::default();
    let app = Router::new().fallback(service).with_state(calls.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (base, calls)
}

async fn service(State(calls): State<Calls>, method: Method, uri: Uri, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_default();
    let path = uri.path().replace("/bott0k3n/", "/bot/");
    if path == "/v1/chat/completions" {
        return axum::Json(model(&body)).into_response();
    }
    let query = uri.query().map(|q| format!("?{}", q.replace('+', "%20")));
    let kept = json!({
        "method": method.as_str(), "path": format!("{path}{}", query.unwrap_or_default()),
        "body": body
    });
    let nth = {
        let mut calls = calls.lock().unwrap();
        calls.push(kept);
        let sent = |c: &&Value| c["path"] == "/messages" || c["path"] == "/bot/sendMessage";
        calls.iter().filter(sent).count()
    };
    let (status, answer) = answer(&path, uri.query().unwrap_or_default(), &body, nth);
    (StatusCode::from_u16(status).unwrap(), axum::Json(answer)).into_response()
}

/// The services that answer in pages: by number, with the last one seen, and with the next one.
fn page(path: &str, query: &str, body: &Value) -> Option<(u16, Value)> {
    let number = query.rsplit('=').next().and_then(|n| n.parse::<u64>().ok());
    let number = number.unwrap_or_default();
    Some(match path {
        "/stock/north" if number > 2 => (200, json!([])),
        "/stock/north" => {
            let boxes = number * 10;
            let first = json!({ "kind": format!("k{number}"), "boxes": boxes });
            let second = json!({ "kind": format!("m{number}"), "boxes": 1 });
            (200, json!([first, second]))
        }
        "/news" => {
            let last = (number < 2).then_some(number + 1);
            let news = format!("news {}", number + 1);
            (200, json!({ "news": [news], "last": last }))
        }
        "/moves" => match body["from"].as_u64().unwrap_or_default() + 1 {
            3 => (404, json!({ "message": "no more moves" })),
            next => (200, json!({ "move": next, "next": next })),
        },
        _ => return None,
    })
}

fn answer(path: &str, query: &str, body: &Value, nth: usize) -> (u16, Value) {
    if let Some(order) = path.strip_prefix("/shop/orders/") {
        return (200, json!({ "order": order, "where": "on its way" }));
    }
    if let Some(answer) = page(path, query, body) {
        return answer;
    }
    match path {
        "/crm/leads" => (201, json!({ "id": 77, "email": body["email"] })),
        "/tickets" => (200, json!({ "id": 5, "team": body["team"] })),
        "/customers" => {
            let mut ana = json!({ "id": 1, "name": "Ana" });
            if let Some(country) = query.strip_prefix("country=") {
                ana["country"] = json!(country);
            }
            let others = [(2, "Bia"), (3, "Caio"), (4, "Duda")];
            let others = others.map(|(id, name)| json!({ "id": id, "name": name }));
            (200, [vec![ana], others.to_vec()].concat().into())
        }
        "/orders" => (
            200,
            json!([
                { "customerId": 1, "total": 10 }, { "customerId": 3, "total": 99.5 },
                { "customerId": 2, "total": 40 }, { "customerId": 9, "total": 1000 }
            ]),
        ),
        "/messages" => (200, json!({ "id": nth, "to": body["to"] })),
        "/charges/good" => (200, json!({ "charge": "ch_1" })),
        "/charges/bad" => (402, json!({ "message": "card refused" })),
        "/reasons/404" => (404, json!({ "message": "no funds" })),
        "/posts" => (
            200,
            json!([
                { "title": "One", "link": "https://b.co/1" },
                { "title": "Two", "link": "https://b.co/2" },
                { "title": "One again", "link": "https://b.co/1" }
            ]),
        ),
        "/bot/sendMessage" => (
            200,
            json!({ "ok": true, "result": {
                "message_id": nth, "date": 1, "chat": { "id": 42 }, "text": body["text"]
            } }),
        ),
        other => (404, json!({ "message": format!("unknown {other}") })),
    }
}

/// A model that uses each tool once, then says what they gave and how many questions it read.
fn assistant(body: &Value) -> Value {
    let all = body["messages"].as_array().unwrap();
    let asked = |m: &&Value| m["role"] == "user";
    let from = all.iter().rposition(|m| m["role"] == "user").unwrap();
    let call = |name: &str, args: Value| {
        json!({ "id": name, "type": "function",
            "function": { "name": name, "arguments": args.to_string() } })
    };
    if from + 1 == all.len() {
        return json!({ "role": "assistant", "content": null, "tool_calls": [
            call("Order_status", json!({ "order": 1042 })),
            call("Calculator", json!({ "input": "2*(3+4)" })),
            call("Shout", json!({ "input": "thanks" }))
        ] });
    }
    let read = all[from..].iter().filter(|m| m["role"] == "tool");
    let read: Vec<&str> = read.filter_map(|m| m["content"].as_str()).collect();
    let count = all.iter().filter(asked).count();
    json!({ "role": "assistant", "content": format!("{} | {count} asked", read.join(" | ")) })
}

/// A model that finds "nothing works" urgent.
fn model(body: &Value) -> Value {
    if body["tools"].is_array() {
        return json!({ "id": "c", "object": "chat.completion", "created": 1, "model": "gpt-4o-mini",
            "choices": [{ "index": 0, "finish_reason": "stop", "message": assistant(body) }],
            "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 } });
    }
    let found = if body.to_string().contains("nothing works") {
        json!({ "urgency": "high", "summary": "All is down" })
    } else {
        json!({ "urgency": "low", "summary": "A thank you" })
    };
    json!({
        "id": "c", "object": "chat.completion", "created": 1, "model": "gpt-4o-mini",
        "choices": [{ "index": 0, "finish_reason": "stop",
            "message": { "role": "assistant", "content": found.to_string() } }],
        "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 }
    })
}

// ------------------------------------------------------------------ the app

struct Dev {
    child: Child,
    base: String,
    log: PathBuf,
}

impl Drop for Dev {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Dev {
    async fn start(dir: &Path, more: &[&str]) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .unwrap()
            .port();
        let log = dir.join("dev.log");
        let child = Command::new(env!("CARGO_BIN_EXE_blokctl"))
            .arg("--cwd")
            .arg(dir)
            .args(["dev", "--port", &port.to_string()])
            .args(more)
            .env_remove("DATABASE_URL")
            .env("BLOK_PUBLIC_APP_URL", format!("http://127.0.0.1:{port}"))
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        let base = format!("http://127.0.0.1:{port}");
        let dev = Self { child, base, log };
        for _ in 0..300 {
            let ready = client().get(format!("{}/ready", dev.base)).send().await;
            if ready.is_ok_and(|r| r.status().is_success()) {
                return dev;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("no answer:\n{}", dev.said());
    }

    fn said(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    async fn post(&self, path: &str, body: &Value) -> (u16, Value) {
        let url = format!("{}/webhook/{path}", self.base);
        let res = client().post(url).json(body).send().await.unwrap();
        let status = res.status().as_u16();
        let text = res.text().await.unwrap();
        let read = serde_json::from_str(&text);
        (status, read.unwrap_or(Value::String(text)))
    }

    /// A call of Slack or of Meta, with its signature.
    async fn signed(&self, path: &str, signature: &str, body: &Value) -> (u16, Value) {
        let call = client()
            .post(format!("{}{path}", self.base))
            .header("x-hub-signature-256", signature)
            .header("x-slack-signature", signature)
            .header("x-slack-request-timestamp", "1")
            .header("typeform-signature", signature)
            .header("stripe-signature", signature);
        let answer = call.json(body).send().await.unwrap();
        (answer.status().as_u16(), answer.json().await.unwrap())
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

/// The workflows of this run, calling the fake services of this run.
fn workflows(into: &Path, base: &str, all: bool) -> Vec<String> {
    let mut names = Vec::new();
    for file in std::fs::read_dir(fixtures()).unwrap().flatten() {
        let name = file.file_name().into_string().unwrap();
        let Some(name) = name.strip_suffix(".json") else {
            continue;
        };
        // Each of these has a test of its own.
        let apart = [
            "18-", "19-", "20-", "21-", "24-", "27-", "28-", "29-", "30-",
        ];
        let apart = apart.iter().any(|own| name.starts_with(own));
        if !apart && (all || !OUTSIDE.contains(&name)) {
            let text = std::fs::read_to_string(file.path()).unwrap();
            let text = text.replace(FAKE, base);
            std::fs::write(into.join(format!("{name}.json")), text).unwrap();
            names.push(name.to_owned());
        }
    }
    names
}

fn connect(dir: &Path, provider: &str, fields: &[&str]) {
    let mut args = vec!["connection", "add", provider, "--name", provider];
    for field in fields {
        args.extend(["--field", field]);
    }
    ok(dir, &args);
}

/// Numbers that are equal are the same, however JSON wrote them.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|w| same(v, w)))
        }
        _ => a == b,
    }
}

/// A new app with all of them imported and checked.
fn imported(given: &Path, base: &str, catalog: Option<&str>, count: usize) -> PathBuf {
    let app = fresh_dir("app");
    ok(&app, &["init", "."]);
    let files = given.to_str().unwrap();
    let mut args = vec!["import", "n8n", files];
    if let Some(from) = catalog {
        args.extend(["--from", from]);
    }
    let report = ok(&app, &args);
    assert_eq!(report.matches("100% translated").count(), count, "{report}");
    assert!(!report.contains("MISSING"), "{report}");
    if catalog.is_some() {
        let install = Command::new("bun")
            .arg("install")
            .current_dir(&app)
            .output();
        assert!(install.unwrap().status.success());
        let telegram = format!("apiBase={base}");
        connect(&app, "telegram", &["token=t0k3n", &telegram]);
        let openai = format!("apiBase={base}/v1");
        connect(&app, "openai", &["apiKey=fake", &openai]);
    }
    ok(&app, &["check"]);
    app
}

#[tokio::test(flavor = "multi_thread")]
async fn common_workflows_answer_and_call_as_they_did_in_n8n() {
    let catalog = std::env::var("BLOK_TEST_CATALOG").ok();
    let (base, calls) = fake().await;
    let given = fresh_dir("files");
    let names = workflows(&given, &base, catalog.is_some());
    assert!(names.len() >= 10, "{names:?}");

    // `33` has a workflow written inside it.
    let app = imported(&given, &base, catalog.as_deref(), names.len() + 1);
    let dev = Dev::start(&app, &[]).await;
    let text = std::fs::read_to_string(fixtures().join("expected/answers.json")).unwrap();
    let expected: Vec<Value> = serde_json::from_str(&text).unwrap();
    let mut tried = 0;
    for want in &expected {
        let name = want["workflow"].as_str().unwrap();
        if !names.iter().any(|n| n == name) {
            continue;
        }
        calls.lock().unwrap().clear();
        if want["status"].is_null() {
            // It starts by the clock: run once by hand.
            ok(
                &app,
                &[
                    "run",
                    "workflows/morning-digest/every-morning@1",
                    "--input",
                    "{}",
                ],
            );
        } else {
            let (status, answer) = dev.post(&name[3..], &want["body"]).await;
            let log = dev.said();
            assert_eq!(want["status"], status, "{name}: {answer}\n{log}");
            assert!(
                same(&want["answer"], &answer),
                "{name}: {want}\nnot {answer}"
            );
        }
        let made = Value::Array(calls.lock().unwrap().clone());
        assert!(
            same(&want["calls"], &made),
            "{name} called {made}\nnot {}",
            want["calls"]
        );
        tried += 1;
    }
    assert!(tried >= 13, "only {tried} requests were compared");
}

/// The workflow n8n called on errors hears of the failures of the ones that named it.
#[tokio::test(flavor = "multi_thread")]
async fn an_error_trigger_hears_of_the_runs_that_fail() {
    let (base, calls) = fake().await;
    let given = fresh_dir("errors");
    let node = |name: &str, kind: &str, params: Value| {
        json!({ "id": name, "name": name, "type": kind, "typeVersion": 2, "position": [0, 0],
            "parameters": params })
    };
    let next = |to: &str| json!({ "main": [[{ "node": to, "type": "main", "index": 0 }]] });
    let breaks = json!({
        "id": "breaks1", "name": "Breaks", "settings": { "errorWorkflow": "alarm1" },
        "nodes": [
            node("Webhook", "n8n-nodes-base.webhook", json!({ "httpMethod": "POST", "path": "breaks" })),
            node("Boom", "n8n-nodes-base.code", json!({ "jsCode": "throw new Error('no stock left');" }))
        ],
        "connections": { "Webhook": next("Boom") }
    });
    let tell = json!({ "method": "POST", "url": format!("{base}/alarm"), "sendBody": true,
        "specifyBody": "json",
        "jsonBody": "={{ { text: $json.workflow.name + ': ' + $json.execution.error.message, step: $json.execution.lastNodeExecuted } }}" });
    let alarm = json!({
        "id": "alarm1", "name": "Alarm", "settings": {},
        "nodes": [node("On error", "n8n-nodes-base.errorTrigger", json!({})),
            node("Tell", "n8n-nodes-base.httpRequest", tell)],
        "connections": { "On error": next("Tell") }
    });
    std::fs::write(given.join("breaks.json"), breaks.to_string()).unwrap();
    std::fs::write(given.join("alarm.json"), alarm.to_string()).unwrap();
    let app = fresh_dir("alarmed");
    ok(&app, &["init", "."]);
    ok(&app, &["import", "n8n", given.to_str().unwrap()]);
    ok(&app, &["check"]);
    let file = app.join("workflows/v1/alarm/on-error/on-error.json");
    let made: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    assert_eq!(made["trigger"]["runs"]["workflows"], json!(["breaks/*"]));

    let dev = Dev::start(&app, &["--workers"]).await;
    let (status, answer) = dev.post("breaks", &json!({})).await;
    assert_eq!(status, 500, "{answer}");
    for _ in 0..200 {
        if !calls.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let calls = calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "{calls:?}\n{}", dev.said());
    let body = &calls[0]["body"];
    assert_eq!(body["step"], "boom", "{body}");
    let text = body["text"].as_str().unwrap();
    assert!(
        text.starts_with("workflows/breaks/webhook@1: ") && text.contains("no stock left"),
        "{text}"
    );
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\xff";

/// A gallery that wants its key in the address, and an album that keeps the forms it gets.
async fn gallery() -> (String, Arc<Mutex<Vec<Vec<u8>>>>) {
    let forms = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let kept = forms.clone();
    let photo = |uri: Uri| async move {
        let status = match uri.query() {
            Some("key=k3y") => StatusCode::OK,
            _ => StatusCode::FORBIDDEN,
        };
        (status, [("content-type", "image/png")], PNG)
    };
    let album = move |body: Bytes| async move {
        kept.lock().unwrap().push(body.to_vec());
        axum::Json(json!({ "saved": true }))
    };
    let router = Router::new()
        .route("/photo.png", axum::routing::get(photo))
        .route("/album", axum::routing::post(album));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });
    (base, forms)
}

/// The photo it downloads goes on, with the item that asked for it, and is sent in a form.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_downloaded_and_sent_with_its_key_in_the_address() {
    let (base, forms) = gallery().await;
    let given = fresh_dir("files-photo");
    let node = |name: &str, kind: &str, version: f64, params: Value| {
        json!({ "id": name, "name": name, "type": kind, "typeVersion": version, "position": [0, 0],
            "parameters": params, "credentials": { "httpQueryAuth": { "id": "1", "name": "Gallery" } } })
    };
    let next = |to: &str| json!({ "main": [[{ "node": to, "type": "main", "index": 0 }]] });
    let get = json!({ "url": format!("{base}/photo.png"), "authentication": "genericCredentialType",
        "genericAuthType": "httpQueryAuth",
        "options": { "response": { "response": { "responseFormat": "file" } } } });
    let send = json!({ "method": "POST", "url": format!("{base}/album"), "sendBody": true,
        "contentType": "multipart-form-data", "bodyParameters": { "parameters": [
            { "name": "tag", "value": "one" }, { "name": "tag", "value": "={{ $json.body.tag }}" },
            { "parameterType": "formBinaryData", "name": "image", "inputDataFieldName": "data" }
        ] } });
    let hook = json!({ "httpMethod": "POST", "path": "photo", "responseMode": "lastNode" });
    let export = json!({
        "name": "Photo", "settings": {},
        "nodes": [node("Webhook", "n8n-nodes-base.webhook", 2.0, hook),
            node("Get", "n8n-nodes-base.httpRequest", 4.2, get),
            node("Send", "n8n-nodes-base.httpRequest", 4.2, send)],
        "connections": { "Webhook": next("Get"), "Get": next("Send") }
    });
    std::fs::write(given.join("photo.json"), export.to_string()).unwrap();
    let app = fresh_dir("photo");
    ok(&app, &["init", "."]);
    let report = ok(&app, &["import", "n8n", given.to_str().unwrap()]);
    assert!(report.contains("--name gallery --field key="), "{report}");
    let connection = ["connection", "add", "http", "--name", "gallery"];
    ok(&app, &[&connection[..], &["--field", "key=k3y"]].concat());
    ok(&app, &["check"]);
    let dev = Dev::start(&app, &[]).await;
    let (status, answer) = dev.post("photo", &json!({ "tag": "two" })).await;
    assert_eq!(
        (status, &answer),
        (200, &json!({ "saved": true })),
        "{}",
        dev.said()
    );
    let received = forms.lock().unwrap().clone();
    assert_eq!(received.len(), 1);
    let text = String::from_utf8_lossy(&received[0]);
    for part in [
        "name=\"tag\"\r\n\r\none",
        "name=\"tag\"\r\n\r\ntwo",
        "filename=\"photo.png\"",
        "image/png",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(received[0].windows(PNG.len()).any(|w| w == PNG));
}

/// Sends a page's form as a browser does, and gives the page that comes back.
async fn fill(url: &str, fields: &[(&str, &str)]) -> String {
    let sent = client()
        .post(url)
        .header("accept", "text/html")
        .form(fields);
    let res = sent.send().await.unwrap();
    let status = res.status();
    let page = res.text().await.unwrap();
    assert!(status.is_success(), "{status}: {page}");
    page
}

/// The first e-mail the app wrote, once there is one.
async fn mailed(app: &Path, dev: &Dev) -> String {
    for _ in 0..200 {
        let files = std::fs::read_dir(app.join(".blok/mail-outbox"));
        if let Some(file) = files.into_iter().flatten().flatten().next() {
            return std::fs::read_to_string(file.path()).unwrap();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("no e-mail was written:\n{}", dev.said());
}

/// A form's page asks, a person answers by the link of an e-mail, and the run goes on with it.
#[tokio::test(flavor = "multi_thread")]
async fn a_form_is_a_page_and_a_question_waits_for_its_answer() {
    let (base, calls) = fake().await;
    let given = fresh_dir("files-visit");
    let export = std::fs::read_to_string(fixtures().join("17-visit-request.json")).unwrap();
    std::fs::write(given.join("visit.json"), export.replace(FAKE, &base)).unwrap();
    let app = fresh_dir("visit");
    ok(&app, &["init", "."]);
    ok(&app, &["import", "n8n", given.to_str().unwrap()]);
    ok(&app, &["check"]);
    let dev = Dev::start(&app, &["--workers"]).await;
    let form = format!("{}/form/visit", dev.base);
    let page = client().get(&form).send().await.unwrap();
    let page = page.text().await.unwrap();
    for part in ["<h1>Visit us</h1>", "How many people?", "name=\"lunch\""] {
        assert!(page.contains(part), "{part}: {page}");
    }
    let answers = [
        ("your_name", "Rui"),
        ("how_many_people", "3"),
        ("lunch", "Yes"),
    ];
    // The run waits for a person, so the page says its own words.
    let page = fill(&form, &answers).await;
    assert!(page.contains("<h1>Received</h1>"), "{page}");
    let mail = mailed(&app, &dev).await;
    assert!(
        mail.contains("Visit of Rui") && mail.contains("3 people"),
        "{mail}"
    );
    let (_, link) = mail.split_once("/approvals/").unwrap();
    let (link, _) = link.split_once('"').unwrap();
    let (id, token) = link.split_once("?token=").unwrap();
    assert!(calls.lock().unwrap().is_empty());
    let answer = [("token", token), ("decision", "approve")];
    fill(&format!("{}/approvals/{id}", dev.base), &answer).await;
    for _ in 0..200 {
        if !calls.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let calls = calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "{calls:?}\n{}", dev.said());
    let want = json!({ "to": "door", "text": "Rui, 3", "lunch": "Yes" });
    assert_eq!(calls[0]["body"], want);
}

/// A new app with the assistant imported, its tools beside it.
fn assistant_app(label: &str, base: &str, from: &str) -> PathBuf {
    let given = fresh_dir(&format!("files-{label}"));
    let export = std::fs::read_to_string(fixtures().join("18-shop-assistant.json")).unwrap();
    let file = given.join("shop.json");
    std::fs::write(&file, export.replace(FAKE, base)).unwrap();
    let app = fresh_dir(label);
    ok(&app, &["init", "."]);
    let args = ["import", "n8n", file.to_str().unwrap(), "--from", from];
    let report = ok(&app, &args);
    assert!(report.contains("100% translated"), "{report}");
    app
}

/// Each tool of an agent is a workflow that says what the model fills (BLOK-541).
#[test]
fn an_agent_s_tools_are_workflows_with_an_input() {
    let bare = fresh_dir("shop-no-catalog");
    let app = assistant_app("shop-tools", FAKE, bare.to_str().unwrap());
    assert!(app.join("blocks/agent.block.json").exists());
    let of = |tool: &str| -> Value {
        let path = format!("workflows/v1/shop-assistant/{tool}/{tool}.json");
        serde_json::from_str(&std::fs::read_to_string(app.join(path)).unwrap()).unwrap()
    };
    let status = of("order-status");
    assert_eq!(status["description"], "Where an order is");
    let order = &status["input"]["properties"]["order"];
    let want = json!({ "type": "number", "description": "The number of the order" });
    assert_eq!(*order, want);
    assert_eq!(status["input"]["required"], json!(["order"]));
    assert!(status["trigger"].is_null());
    assert_eq!(of("shout")["input"]["required"], json!(["input"]));
}

/// The agent answers with its tools and remembers the conversation, as it did in n8n (BLOK-541).
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_uses_its_tools_and_remembers() {
    let Ok(catalog) = std::env::var("BLOK_TEST_CATALOG") else {
        return;
    };
    let (base, calls) = fake().await;
    let app = assistant_app("shop-asked", &base, &catalog);
    let openai = format!("apiBase={base}/v1");
    connect(&app, "openai", &["apiKey=fake", &openai]);
    ok(&app, &["check"]);
    let dev = Dev::start(&app, &["--workers"]).await;
    for asked in 1..=2 {
        let question = json!({ "who": "ana", "question": "Where is 1042?" });
        let (status, run) = dev.post("shop-assistant", &question).await;
        assert_eq!(status, 202, "{run}\n{}", dev.said());
        let body = ended(&dev, run["runId"].as_str().unwrap()).await;
        let reply = format!(
            "[{{\"order\":\"1042\",\"where\":\"on its way\"}}] | 14 | THANKS! | {asked} asked"
        );
        assert_eq!(body, json!({ "reply": reply, "to": "ana" }));
    }
    let calls = calls.lock().unwrap().clone();
    let looked = calls.iter().filter(|c| c.to_string().contains("who=ana"));
    assert_eq!(looked.count(), 2, "{calls:?}");
}

/// What a run's route would have answered, once it ended.
async fn ended(dev: &Dev, run: &str) -> Value {
    let url = format!("{}/__blok/api/runs/{run}", dev.base);
    for _ in 0..200 {
        let seen = client().get(&url).send().await.unwrap();
        let seen: Value = seen.json().await.unwrap();
        let seen = seen.get("run").unwrap_or(&seen);
        if seen["status"] == "completed" {
            return seen["output"]["$http"]["body"].clone();
        }
        assert_ne!(seen["status"], "failed", "{seen}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{run} did not end:\n{}", dev.said());
}

/// A model of vectors and one that answers, in place of the catalog's: a word is one of 16 numbers,
/// and the answer is what the model was told.
fn own_models(app: &Path) {
    let node = |name: &str, input: Value, output: Value, code: &str| {
        let dir = app.join("nodes/v1/openai").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let closed = |fields: Value| json!({ "type": "object", "properties": fields, "additionalProperties": false });
        let contract = json!({
            "id": format!("openai/{name}@1"), "description": "For this test.",
            "input": closed(input), "output": closed(output), "errors": [], "effects": [],
            "connections": { "openai": { "provider": "openai" } }
        });
        std::fs::write(
            dir.join(format!("{name}.contract.json")),
            contract.to_string(),
        )
        .unwrap();
        std::fs::write(dir.join(format!("{name}.mjs")), code).unwrap();
    };
    let (text, list) = (json!({ "type": "string" }), json!({ "type": "array" }));
    node(
        "embed",
        json!({ "model": text, "inputs": list }),
        json!({ "vectors": { "type": "array", "items": { "type": "array", "items": { "type": "number" } } } }),
        r"const vector = (text) => {
  const v = Array(16).fill(0.01);
  for (const word of text.toLowerCase().match(/[a-z0-9]+/g) ?? []) {
    let h = 7;
    for (const c of word) h = (h * 31 + c.charCodeAt(0)) >>> 0;
    v[h % 16] += 1;
  }
  const size = Math.hypot(...v);
  return v.map((x) => Number((x / size).toFixed(6)));
};
export default async ({ inputs }) => ({ vectors: inputs.map(vector) });
",
    );
    node(
        "chat",
        json!({ "model": text, "system": text, "messages": list, "temperature": { "type": "number" } }),
        json!({ "text": text }),
        "export default async ({ system, messages }) => ({ text: `${system} | ${messages[0].content}` });\n",
    );
}

/// Texts are cut, kept, found and answered from as in n8n, whose memory is a table here (BLOK-551).
#[tokio::test(flavor = "multi_thread")]
async fn a_library_finds_its_texts_by_their_meaning() {
    let app = fresh_dir("library");
    ok(&app, &["init", "."]);
    let bare = fresh_dir("library-no-catalog");
    let file = fixtures().join("19-library.json");
    let (file, bare) = (file.to_str().unwrap(), bare.to_str().unwrap());
    let args = ["import", "n8n", file, "--from", bare];
    let report = ok(&app, &args);
    assert!(report.contains("100% translated"), "{report}");
    own_models(&app);
    connect(&app, "openai", &["apiKey=fake"]);
    ok(&app, &["check"]);
    let dev = Dev::start(&app, &[]).await;

    // What the real n8n answered.
    let keep = json!({ "pages": [
        { "title": "Opening hours", "text": "The library opens at nine.\n\nOn Sundays it opens at noon and closes at five in the afternoon." },
        { "title": "Loans", "text": "A book may be kept for three weeks.\nA film may be kept for two days." }
    ] });
    let piece = |title: &str, line: u8, text: &str| json!({ "title": title, "lines": { "from": line, "to": line }, "text": text });
    let (hours, loans) = ("Opening hours", "Loans");
    let kept = json!([
        piece(hours, 1, "The library opens at nine."),
        piece(
            hours,
            3,
            "On Sundays it opens at noon and closes at five in the"
        ),
        piece(hours, 3, "and closes at five in the afternoon."),
        piece(loans, 1, "A book may be kept for three weeks."),
        piece(loans, 2, "A film may be kept for two days."),
    ]);
    let (status, body) = dev.post("library/keep", &keep).await;
    assert_eq!((status, &body), (200, &kept), "{}", dev.said());

    let about = json!({ "about": "when does it open on Sundays" });
    let found = json!([
        { "title": hours, "text": "On Sundays it opens at noon and closes at five in the", "score": 0.4919 },
        { "title": hours, "text": "and closes at five in the afternoon.", "score": 0.3634 }
    ]);
    let (status, body) = dev.post("library/find", &about).await;
    assert_eq!((status, &body), (200, &found), "{}", dev.said());

    let question = "How long may a film be kept?";
    let told = "Answer from these pages only:\nA film may be kept for two days.";
    let (status, body) = dev
        .post("library/ask", &json!({ "question": question }))
        .await;
    let answer = json!([{ "response": format!("{told} | {question}") }]);
    assert_eq!((status, &body), (200, &answer), "{}", dev.said());
}

/// The page a person gets, once the run has one for them.
async fn page_of(url: &str) -> String {
    for _ in 0..100 {
        let res = client().get(url).send().await.unwrap();
        let waits = res.headers().contains_key("refresh");
        let (status, page) = (res.status(), res.text().await.unwrap());
        assert!(status.is_success(), "{status}: {page}");
        if !waits {
            return page;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("no page came at {url}");
}

/// A form of two pages is one run that waits between them, at an address nobody can guess, and its
/// last page has the words of the workflow (BLOK-539).
#[tokio::test(flavor = "multi_thread")]
async fn a_form_goes_on_to_its_next_page() {
    let (base, calls) = fake().await;
    let app = alone("29-table-booking", &base);
    ok(&app, &["check"]);
    let dev = Dev::start(&app, &["--workers"]).await;
    let sent = client().post(format!("{}/form/table", dev.base));
    let sent = sent
        .header("accept", "text/html")
        .form(&[("your_name", "Ana")]);
    let next = sent.send().await.unwrap().url().clone();
    let (_, address) = next.path().split_once("/form-waiting/").unwrap();
    assert_eq!(address.len(), 36, "{next}");
    let page = page_of(next.as_str()).await;
    for part in ["<h1>Which evening?</h1>", "Evening for Ana", "Saturday"] {
        assert!(page.contains(part), "{part}: {page}");
    }
    assert!(calls.lock().unwrap().is_empty());

    // An answer the page does not take comes back beside its field, and the run waits on.
    let wrong = client().post(next.as_str()).header("accept", "text/html");
    let wrong = wrong.form(&[("field_1", "Monday")]).send().await.unwrap();
    assert_eq!(wrong.status(), 422);
    let answers = [("field_1", "Friday"), ("field_2", "4")];
    fill(next.as_str(), &answers).await;
    let mut told = told(&calls, 1).await;
    let page = told[0]["page"].as_object_mut().unwrap();
    assert!(page.remove("submittedAt").is_some());
    let want = json!([{ "to": "kitchen", "name": "Ana", "page": {
        "greeting": "<p>Hello <b>Ana</b></p>", "Evening for Ana": "Friday", "How many people": 4,
        "room": "garden", "formMode": "production" } }]);
    assert_eq!(Value::Array(told), want, "{}", dev.said());
    let last = page_of(next.as_str()).await;
    assert!(
        last.contains("Booked") && last.contains("See you, Ana."),
        "{last}"
    );
}

/// A run gives the address that goes on with it to another service, and waits for its call: only
/// the first one counts (BLOK-539).
#[tokio::test(flavor = "multi_thread")]
async fn a_run_waits_for_a_call_from_outside() {
    let (base, calls) = fake().await;
    let app = alone("30-kitchen-answer", &base);
    ok(&app, &["check"]);
    let dev = Dev::start(&app, &["--workers"]).await;
    dev.post("kitchen-answer", &json!({ "wish": "No nuts" }))
        .await;
    let asked = told(&calls, 1).await;
    let address = asked[0]["answer"].as_str().unwrap().to_owned();
    assert!(address.contains("/webhook-waiting/"), "{address}");
    calls.lock().unwrap().clear();

    let call = async || {
        let sent = client()
            .post(&address)
            .json(&json!({ "answer": "of course" }));
        let res = sent.send().await.unwrap();
        (res.status().as_u16(), res.json::<Value>().await.unwrap())
    };
    let get = client().get(&address).send().await.unwrap();
    assert_eq!(get.status(), 404, "it waits for a POST");
    let started = (200, json!({ "message": "Workflow was started" }));
    assert_eq!(call().await, started, "{}", dev.said());
    let mut told = told(&calls, 1).await;
    // Like a webhook's item, it leaves out n8n's own `webhookUrl` and `executionMode`.
    let got = told[0]["got"].as_array_mut().unwrap();
    got.sort_by_key(ToString::to_string);
    let want = json!([{ "to": "guest", "text": "No nuts: of course",
        "got": ["body", "headers", "params", "query"] }]);
    assert_eq!(Value::Array(told), want);
    assert_eq!(call().await.0, 409);
}

/// A new app with one of the workflows, brought with no catalog.
fn alone(name: &str, base: &str) -> PathBuf {
    let given = fresh_dir(&format!("files-{name}"));
    let export = std::fs::read_to_string(fixtures().join(format!("{name}.json"))).unwrap();
    let file = given.join("one.json");
    std::fs::write(&file, export.replace(FAKE, base)).unwrap();
    let app = fresh_dir(name);
    ok(&app, &["init", "."]);
    let (file, empty) = (file.to_str().unwrap(), given.to_str().unwrap());
    let report = ok(&app, &["import", "n8n", file, "--from", empty]);
    assert!(report.contains("100% translated"), "{report}");
    app
}

/// An MCP server is one of the app, on the same path and with the same key, and each tool a
/// workflow (BLOK-561). The texts are the real n8n's.
#[tokio::test(flavor = "multi_thread")]
async fn an_mcp_server_keeps_its_address_its_key_and_its_tools() {
    let (base, _) = fake().await;
    let app = alone("20-shop-tools", &base);
    let add = ["connection", "add", "custom", "--name", "shop-key"];
    ok(&app, &[&add[..], &["--field", "value=s3cret"]].concat());
    ok(&app, &["check"]);
    let dev = Dev::start(&app, &[]).await;
    let url = format!("{}/mcp/shop-tools", dev.base);
    let ask = async |key: &str, method: &str, params: Value| -> (u16, Value) {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let sent = client().post(&url).bearer_auth(key).json(&body).send();
        let res = sent.await.unwrap();
        (res.status().as_u16(), res.json().await.unwrap())
    };
    assert_eq!(ask("wrong", "tools/list", json!({})).await.0, 401);
    let (_, listed) = ask("s3cret", "tools/list", json!({})).await;
    let tools = listed["result"]["tools"].as_array().unwrap();
    let find = |name: &str| tools.iter().find(|t| t["name"] == name).unwrap();
    assert_eq!(tools.len(), 3, "{listed}");
    assert_eq!(
        find("Order_status")["inputSchema"],
        json!({ "type": "object", "required": ["order"], "properties": {
            "order": { "type": "number", "description": "The number of the order" },
            "language": { "type": "string", "description": "The language of the answer", "default": "en" }
        } })
    );
    let days = "How many days a delivery to a state takes";
    assert_eq!(find("Delivery_days")["description"], days);
    for (name, given, want, refused) in [
        (
            "Order_status",
            json!({ "order": 1042 }),
            r#"[{"order":"1042","where":"on its way"}]"#,
            false,
        ),
        ("Calculator", json!({ "input": "2*(3+4)" }), "14", false),
        ("Delivery_days", json!({ "state": "SP" }), "1 day(s)", false),
        (
            "Delivery_days",
            json!({ "state": "AM" }),
            "No delivery to AM",
            true,
        ),
    ] {
        let call = json!({ "name": name, "arguments": given });
        let (_, said) = ask("s3cret", "tools/call", call).await;
        let said = &said["result"];
        let text = said["content"][0]["text"].as_str().unwrap();
        assert_eq!(said["isError"], refused, "{said}\n{}", dev.said());
        assert!(
            if refused {
                text.contains(want)
            } else {
                text == want
            },
            "{said}"
        );
    }
}

/// A model that reads a review: what it is about, and how the person feels.
const READER: &str = r#"export default async ({ messages }) => {
  const text = messages.at(-1).content;
  const has = (word) => text.includes(word);
  const about = has("expensive") ? ["Price"] : has("colours") ? [] : ["Delivery"];
  const said = { categories: about,
    sentiment: has("never") ? "Negative" : has("a day") ? "Positive" : "Neutral", strength: 0.8, confidence: 0.9 };
  return { text: JSON.stringify(said) };
};
"#;

/// A model sorts the items: each goes on by the branch of its answer, as in n8n (BLOK-562).
#[tokio::test(flavor = "multi_thread")]
async fn a_model_sorts_the_items_by_branch() {
    let app = alone("21-sort-the-reviews", FAKE);
    own_models(&app);
    let chat = app.join("nodes/v1/openai/chat");
    std::fs::write(chat.join("chat.mjs"), READER).unwrap();
    let contract = chat.join("chat.contract.json");
    let text = std::fs::read_to_string(&contract).unwrap();
    let mut read: Value = serde_json::from_str(&text).unwrap();
    read["input"]["properties"]["schema"] = json!({ "type": "object" });
    std::fs::write(&contract, read.to_string()).unwrap();
    connect(&app, "openai", &["apiKey=fake"]);
    ok(&app, &["check"]);
    let dev = Dev::start(&app, &[]).await;
    let review = |name: &str, text: &str| json!({ "name": name, "text": text });
    let given = json!({ "reviews": [
        review("Ana", "It came in a day."), review("Bia", "It never came."), review("Caio", "Too expensive."),
        review("Duda", "Nice colours."), review("Eva", "It came.")
    ] });
    let (status, body) = dev.post("sort-the-reviews", &given).await;
    let to = |desk: &str, note: &str| json!({ "desk": desk, "note": note });
    // Eva's is neutral, and nothing hangs from that branch.
    let want = json!([
        to("delivery", "Thanks, Ana"),
        to("delivery", "Sorry, Bia: Negative"),
        to("price", "Caio: Too expensive."),
        to("other", "Duda"),
    ]);
    assert_eq!((status, &body), (200, &want), "{}", dev.said());
}

/// The Nodes that check who called, in place of the catalog's: here `yes` is a signature.
fn own_guards(app: &Path) {
    let any = |names: &[&str]| -> Value {
        let fields = names.iter().map(|n| ((*n).to_owned(), json!({})));
        json!({ "type": "object", "properties": fields.collect::<serde_json::Map<_, _>>(),
            "additionalProperties": false })
    };
    let node = |id: &str, input: &[&str], output: &[&str], code: &str| {
        let (family, name) = id.split_once('/').unwrap();
        let dir = app.join("nodes/v1").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let contract = json!({
            "id": format!("{id}@1"), "description": "For this test.", "input": any(input), "output": any(output),
            "errors": [if id.contains("confirm") { "forbidden" } else { "invalid_signature" }], "effects": [],
            "connections": { family.split('-').next().unwrap(): { "provider": family } }
        });
        let file = |end: &str| dir.join(format!("{name}.{end}"));
        std::fs::write(file("contract.json"), contract.to_string()).unwrap();
        let code = format!(
            "const no = () => {{ throw Object.assign(new Error('no'), {{ code: 'invalid_signature' }}); }};\n\
             export default async (i) => ({{ {code} }});\n"
        );
        std::fs::write(file("mjs"), code).unwrap();
    };
    let status = "status: i.signature === 'yes' ? 'valid' : no()";
    let meta = ["signature", "body"];
    for id in ["whatsapp-cloud/verify-webhook", "typeform/verify-webhook"] {
        node(id, &meta, &["status"], status);
    }
    let stripe = ["signature", "payload"];
    node("stripe/verify-webhook", &stripe, &["status"], status);
    let answer = "$http: { status: 200, rawText: i.query['hub.challenge'] }";
    node(
        "whatsapp-cloud/confirm-webhook",
        &["query"],
        &["$http"],
        answer,
    );
    let asked = ["signature", "body", "timestamp"];
    let heard = "event: i.signature === 'yes' ? JSON.parse(i.body) : no(), challenge: JSON.parse(i.body).challenge ?? null";
    node(
        "slack/verify-webhook",
        &asked,
        &["event", "challenge"],
        heard,
    );
}

/// What Meta sends for some changes.
fn changes(all: Vec<Value>) -> Value {
    let change = |value| json!({ "value": value, "field": "messages" });
    let all: Vec<Value> = all.into_iter().map(change).collect();
    json!({ "object": "whatsapp_business_account", "entry": [{ "id": "1", "changes": all }] })
}

/// The bodies of the calls, once there are so many of them.
async fn told(calls: &Calls, many: usize) -> Vec<Value> {
    let read = || -> Vec<Value> {
        let calls = calls.lock().unwrap();
        calls.iter().map(|c| c["body"].clone()).collect()
    };
    for _ in 0..100 {
        if read().len() >= many {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut told = read();
    told.sort_by_key(ToString::to_string);
    told
}

/// A message on `WhatsApp` or in a Slack channel starts the workflow, for the messages n8n took
/// (BLOK-565).
#[tokio::test(flavor = "multi_thread")]
async fn a_message_starts_the_workflow_and_the_app_is_answered_at_once() {
    let (base, calls) = fake().await;
    let app = alone("24-shop-messages", &base);
    own_guards(&app);
    let named = ["connection", "add", "whatsapp-cloud", "--name", "whatsapp"];
    ok(&app, &[&named[..], &["--field", "appSecret=x"]].concat());
    connect(&app, "slack", &["signingSecret=x"]);
    ok(&app, &["check"]);
    let dev = Dev::start(&app, &["--workers"]).await;
    let send =
        async |path: &str, signature: &str, body: Value| dev.signed(path, signature, &body).await;
    let (whatsapp, slack) = ("/whatsapp/shop-messages", "/slack/shop-messages");
    let said = |text: &str| json!({ "messages": [{ "from": "55", "type": "text", "text": { "body": text } }] });
    let read = json!({ "statuses": [{ "id": "1", "status": "read" }] });
    let received = (200, json!({ "received": true }));
    let two = changes(vec![said("Oi"), said("Tudo bem?")]);
    assert_eq!(send(whatsapp, "yes", two).await, received);
    assert_eq!(send(whatsapp, "yes", changes(vec![read])).await, received);
    let stranger = send(whatsapp, "no", changes(vec![said("Let me in")])).await;
    assert_eq!(stranger.0, 401);
    let asks = format!("{}{whatsapp}?hub.mode=subscribe&hub.challenge=77", dev.base);
    let confirmed = client().get(asks).send().await.unwrap();
    assert_eq!(confirmed.text().await.unwrap(), "77");

    let event = |channel: &str, user: &str, text: &str| {
        json!({ "type": "event_callback",
            "event": { "type": "message", "channel": channel, "user": user, "text": text } })
    };
    let fine = (200, json!({ "challenge": null }));
    assert_eq!(
        send(slack, "yes", event("C2", "U1", "Elsewhere")).await,
        fine
    );
    assert_eq!(
        send(slack, "yes", event("C1", "UBOT", "Its own")).await,
        fine
    );
    assert_eq!(
        send(slack, "yes", event("C1", "U1", "Any news?")).await,
        fine
    );
    assert_eq!(send(slack, "no", event("C1", "U1", "Forged")).await.0, 401);
    let first = json!({ "type": "url_verification", "challenge": "abc" });
    assert_eq!(
        send(slack, "yes", first).await,
        (200, json!({ "challenge": "abc" }))
    );

    let to = |from: &str, text: &str| json!({ "from": from, "text": text });
    let want = [to("55", "Oi"), to("55", "Tudo bem?"), to("U1", "Any news?")];
    assert_eq!(told(&calls, 3).await, want, "{}", dev.said());
}

/// An answered form and a payment start the workflow by a signed call, with the item n8n made of
/// each (BLOK-609).
#[tokio::test(flavor = "multi_thread")]
async fn a_form_and_a_payment_start_the_workflow_by_a_signed_call() {
    let (base, calls) = fake().await;
    let app = alone("27-paid-or-asked", &base);
    own_guards(&app);
    connect(&app, "typeform", &["webhookSecret=x"]);
    connect(&app, "stripe", &["webhookSecret=x"]);
    ok(&app, &["check"]);
    let dev = Dev::start(&app, &["--workers"]).await;
    let send =
        async |path: &str, signature: &str, body: Value| dev.signed(path, signature, &body).await;
    let (typeform, stripe) = ("/typeform/paid-or-asked", "/stripe/paid-or-asked");
    let field = |id: &str, title: &str| json!({ "id": id, "title": title, "type": "short_text" });
    let said = |id: &str, text: &str| json!({ "type": "text", "text": text, "field": { "id": id, "type": "short_text" } });
    let answered = json!({ "event_type": "form_response", "form_response": { "form_id": "F1",
        "definition": { "fields": [field("a", "Your name?"), field("b", "What would you change?")] },
        "answers": [said("a", "Ana"), said("b", "The colours")] } });
    let paid = |kind: &str| json!({ "type": kind, "data": { "object": { "amount": 1250 } } });
    let received = (200, json!({ "received": true }));
    assert_eq!(send(typeform, "yes", answered.clone()).await, received);
    assert_eq!(send(typeform, "no", answered).await.0, 401);
    assert_eq!(
        send(stripe, "yes", paid("charge.succeeded")).await,
        received
    );
    // Taken, and nothing starts: the workflow did not ask for it.
    assert_eq!(send(stripe, "yes", paid("charge.failed")).await, received);
    let want = [
        json!({ "from": "Ana", "text": "The colours" }),
        json!({ "from": "Stripe", "text": 1250 }),
    ];
    assert_eq!(told(&calls, 2).await, want, "{}", dev.said());
}

/// A model that says what is on the photo it got, a line for each thing.
const LOOKER: &str = r#"export default async ({ system, messages }) => {
  const said = JSON.stringify(messages);
  const all = ["data:image/png;base64,iVBORw0KGgo=", "What is on the shelf of Ana's?", "a list of 3 items"];
  const lost = all.filter((part) => !said.includes(part));
  if (system !== "Name only products" || lost.length) throw new Error(`Not there: ${lost} in ${system} ${said}`);
  return { text: "Mugs\nTea towels\nHoney" };
};
"#;

/// A photo goes to the model with the question, and its answer is an item for each line, as in n8n
/// (BLOK-606).
#[tokio::test(flavor = "multi_thread")]
async fn a_model_sees_a_photo_and_answers_with_a_list() {
    let app = alone("28-shelf-photo", FAKE);
    own_models(&app);
    std::fs::write(app.join("nodes/v1/openai/chat/chat.mjs"), LOOKER).unwrap();
    connect(&app, "openai", &["apiKey=fake"]);
    ok(&app, &["check"]);
    let dev = Dev::start(&app, &[]).await;
    let given = json!({ "shop": "Ana's", "photo": "iVBORw0KGgo=" });
    let (status, body) = dev.post("shelf-photo", &given).await;
    let want = json!([{ "text": "Mugs" }, { "text": "Tea towels" }, { "text": "Honey" }]);
    assert_eq!((status, &body), (200, &want), "{}", dev.said());
}

/// What has no translation stays in the app as a step that stops the run, named in the report.
#[test]
fn what_is_not_translated_stops_the_run_and_is_in_the_report() {
    let given = fresh_dir("missing");
    let node = |name: &str, kind: &str, params: Value| {
        json!({ "id": name, "name": name, "type": kind, "typeVersion": 1, "position": [0, 0],
            "parameters": params })
    };
    let export = json!({
        "name": "Half known", "settings": {},
        "nodes": [
            node("Webhook", "n8n-nodes-base.webhook", json!({ "httpMethod": "POST", "path": "half" })),
            node("Ask the oracle", "n8n-nodes-oracle.oracle", json!({ "question": "why" })),
            node("Never used", "n8n-nodes-base.noOp", json!({}))
        ],
        "connections": { "Webhook": { "main": [[{ "node": "Ask the oracle", "type": "main", "index": 0 }]] } }
    });
    let file = given.join("half.json");
    std::fs::write(&file, export.to_string()).unwrap();
    let app = fresh_dir("half");
    ok(&app, &["init", "."]);
    // An empty folder in place of the catalog: the report says it could not be read.
    let bare = fresh_dir("no-catalog");
    let (file, bare) = (file.to_str().unwrap(), bare.to_str().unwrap());
    let args = ["import", "n8n", file, "--from", bare, "--json"];
    let report: Value = serde_json::from_str(&ok(&app, &args)).unwrap();
    let report = &report["workflows"][0];
    assert_eq!(report["missing"], 1, "{report}");
    let nodes = report["nodes"].as_array().unwrap();
    let of = |name: &str| nodes.iter().find(|n| n["name"] == name).unwrap();
    assert_eq!(of("Ask the oracle")["status"], "missing");
    assert_eq!(of("Never used")["status"], "not_used");
    let page = std::fs::read_to_string(app.join("import-n8n/half-known.md")).unwrap();
    assert!(page.contains("Ask the oracle"), "{page}");

    ok(&app, &["check"]);
    let input = r#"{"body":{}}"#;
    let ran = blokctl(
        &app,
        &["run", "workflows/half-known/webhook@1", "--input", input],
    );
    let said = String::from_utf8_lossy(&ran.stderr).into_owned();
    assert!(!ran.status.success(), "{said}");
    assert!(
        said.contains("not_translated") && said.contains("Ask the oracle"),
        "{said}"
    );

    // A second import of the same workflow keeps what a person changed, unless told to replace it.
    let again = blokctl(&app, &["import", "n8n", file, "--from", bare]);
    assert!(!again.status.success());
    ok(&app, &["import", "n8n", file, "--from", bare, "--force"]);
}
