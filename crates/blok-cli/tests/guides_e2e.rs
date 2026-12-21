//! Every guide's example under `docs/guides/<topic>/example/` works (Plane BLOK-24): on a copy of
//! it, `blokctl check`, `doctor`, `doctor --reuse` and `test` pass, `deploy init` writes its files
//! for each target its `smoke.json` names, and a real `blokctl dev` answers each request of its
//! `smoke.json` as written. The documentation site (`docs/site`, Plane BLOK-25) is checked the
//! same way. Needs `node` on PATH (every example enables `runtime.nodejs`).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");

fn guides_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/guides")
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let name = entry.file_name();
        if name == ".blok" || name == "node_modules" {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            copy_dir(&path, &to.join(&name));
        } else {
            std::fs::copy(&path, to.join(&name)).unwrap();
        }
    }
}

fn blokctl(dir: &Path, args: &[&str]) -> String {
    let out = Command::new(BIN)
        .arg("--cwd")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.status.success(),
        "blokctl {args:?} in {}:\n{text}",
        dir.display()
    );
    text
}

struct DevServer {
    child: Child,
    log: Arc<Mutex<String>>,
    base: String,
}

impl Drop for DevServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl DevServer {
    async fn start(dir: &Path, workers: bool, env: &BTreeMap<String, String>) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut cmd = Command::new(BIN);
        cmd.arg("--cwd")
            .arg(dir)
            .args(["dev", "--port", &port.to_string()]);
        if workers {
            cmd.arg("--workers");
        }
        let mut child = cmd
            .envs(env)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stderr = child.stderr.take().unwrap();
        let log = Arc::new(Mutex::new(String::new()));
        let sink = Arc::clone(&log);
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let mut log = sink.lock().unwrap();
                log.push_str(&line);
                log.push('\n');
            }
        });
        let server = Self {
            child,
            log,
            base: format!("http://127.0.0.1:{port}"),
        };
        let deadline = Instant::now() + Duration::from_mins(1);
        while Instant::now() < deadline {
            if reqwest::get(format!("{}/ready", server.base))
                .await
                .is_ok_and(|r| r.status().is_success())
            {
                return server;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        panic!(
            "blokctl dev never got ready:\n{}",
            server.log.lock().unwrap()
        );
    }
}

/// Standard Webhooks headers for `body` under a `whsec_` secret.
fn standard_webhook_headers(secret: &str, id: &str, body: &str) -> Vec<(String, String)> {
    let key = B64.decode(secret.trim_start_matches("whsec_")).unwrap();
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        .to_string();
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &key);
    let tag = ring::hmac::sign(&key, format!("{id}.{ts}.{body}").as_bytes());
    vec![
        ("webhook-id".to_owned(), id.to_owned()),
        ("webhook-timestamp".to_owned(), ts),
        (
            "webhook-signature".to_owned(),
            format!("v1,{}", B64.encode(tag.as_ref())),
        ),
    ]
}

/// Whether every field of `want` is in `got` with the same value (objects compared as subsets).
fn json_subset(want: &Value, got: &Value) -> bool {
    match (want, got) {
        (Value::Object(w), Value::Object(g)) => w
            .iter()
            .all(|(k, v)| g.get(k).is_some_and(|gv| json_subset(v, gv))),
        _ => want == got,
    }
}

fn fill(text: &str, vars: &BTreeMap<String, String>) -> String {
    vars.iter().fold(text.to_owned(), |acc, (k, v)| {
        acc.replace(&format!("{{{{{k}}}}}"), v)
    })
}

async fn send(server: &DevServer, req: &Value, vars: &BTreeMap<String, String>) -> (u16, String) {
    let http = reqwest::Client::new();
    let method = reqwest::Method::from_bytes(req["method"].as_str().unwrap().as_bytes()).unwrap();
    let url = format!("{}{}", server.base, req["path"].as_str().unwrap());
    let mut builder = http.request(method, url);
    let body = match (&req["rawBody"], &req["body"]) {
        (Value::String(raw), _) => Some(raw.clone()),
        (_, Value::Null) => None,
        (_, body) => Some(body.to_string()),
    };
    if let Some(body) = &body {
        builder = builder
            .header("content-type", "application/json")
            .body(body.clone());
        if let Some(sign) = req.get("sign") {
            let headers = standard_webhook_headers(
                sign["secret"].as_str().unwrap(),
                sign["id"].as_str().unwrap(),
                body,
            );
            for (name, value) in headers {
                builder = builder.header(name, value);
            }
        }
    }
    if let Some(headers) = req["headers"].as_object() {
        for (name, value) in headers {
            builder = builder.header(name, fill(value.as_str().unwrap(), vars));
        }
    }
    let res = builder.send().await.unwrap();
    (res.status().as_u16(), res.text().await.unwrap_or_default())
}

/// Whether an answer is what the request expects.
fn answers_as_expected(req: &Value, status: u16, text: &str) -> bool {
    let json: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    u64::from(status) == req["status"].as_u64().unwrap()
        && req.get("json").is_none_or(|want| json_subset(want, &json))
        && req["contains"]
            .as_str()
            .is_none_or(|needle| text.contains(needle))
}

async fn run_smoke(dir: &Path, smoke: &Value) {
    for conn in smoke["connections"].as_array().into_iter().flatten() {
        let mut args = vec![
            "connection".to_owned(),
            "add".to_owned(),
            conn["provider"].as_str().unwrap().to_owned(),
            "--name".to_owned(),
            conn["name"].as_str().unwrap().to_owned(),
        ];
        for (k, v) in conn["fields"].as_object().unwrap() {
            args.push("--field".to_owned());
            args.push(format!("{k}={}", v.as_str().unwrap()));
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        blokctl(dir, &args);
    }
    let env: BTreeMap<String, String> = smoke["env"]
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_owned()))
                .collect()
        })
        .unwrap_or_default();
    let workers = smoke["workers"].as_bool().unwrap_or(false);
    let server = DevServer::start(dir, workers, &env).await;
    let mut vars = BTreeMap::new();
    for req in smoke["requests"].as_array().unwrap() {
        let deadline = Instant::now() + Duration::from_secs(20);
        let (status, text) = loop {
            let (status, text) = send(&server, req, &vars).await;
            let done = answers_as_expected(req, status, &text);
            if done || !req["eventually"].as_bool().unwrap_or(false) || Instant::now() > deadline {
                break (status, text);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        };
        assert!(
            answers_as_expected(req, status, &text),
            "{}: {req} answered {status} {text}\nServer log:\n{}",
            dir.display(),
            server.log.lock().unwrap()
        );
        if let Some(field) = req["save"].as_str() {
            let json: Value = serde_json::from_str(&text).unwrap();
            vars.insert(field.to_owned(), json[field].as_str().unwrap().to_owned());
        }
    }
}

async fn check_example(topic: &str) {
    check_app(topic, &guides_dir().join(topic).join("example")).await;
}

async fn check_app(topic: &str, example: &Path) {
    assert!(
        example.join("blok.json").is_file(),
        "{topic} has no example"
    );
    let dir = std::env::temp_dir().join(format!("blok-guide-{topic}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy_dir(example, &dir);
    blokctl(&dir, &["check"]);
    blokctl(&dir, &["doctor"]);
    blokctl(&dir, &["doctor", "--reuse"]);
    let tested = blokctl(&dir, &["test"]);
    assert!(!tested.contains("FAIL"), "{topic}: {tested}");
    let smoke: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("smoke.json")).unwrap()).unwrap();
    for target in smoke["deploy"].as_array().into_iter().flatten() {
        let target = target.as_str().unwrap();
        blokctl(&dir, &["deploy", "init", "--target", target]);
        assert!(
            dir.join("Dockerfile").is_file(),
            "{target} wrote no Dockerfile"
        );
        blokctl(&dir, &["cloud", "verify"]);
    }
    run_smoke(&dir, &smoke).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn every_guide_has_an_example_and_a_page() {
    let mut topics = 0;
    for entry in std::fs::read_dir(guides_dir()).unwrap().flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(
            entry.path().join("README.md").is_file(),
            "{name} has no README.md"
        );
        assert!(
            entry.path().join("example/smoke.json").is_file(),
            "{name} has no example/smoke.json"
        );
        topics += 1;
    }
    assert!(topics >= 6, "only {topics} guides");
}

#[tokio::test]
async fn guide_auth() {
    check_example("auth").await;
}

#[tokio::test]
async fn guide_ctx_sql() {
    check_example("ctx-sql").await;
}

#[tokio::test]
async fn guide_queues() {
    check_example("queues").await;
}

#[tokio::test]
async fn guide_webhooks() {
    check_example("webhooks").await;
}

#[tokio::test]
async fn guide_deploy() {
    check_example("deploy").await;
}

#[tokio::test]
async fn guide_observability() {
    check_example("observability").await;
}

#[tokio::test]
async fn the_documentation_site() {
    check_app("site", &guides_dir().join("../site")).await;
}
