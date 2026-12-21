//! The documentation site (`docs/site`, Plane BLOK-25) is a BLOK app that works: on a copy of it,
//! `blokctl check`, `doctor` and `doctor --reuse` pass, and a real `blokctl dev` answers each
//! request of its `smoke.json` as written. Needs `node` on PATH (the site enables
//! `runtime.nodejs`).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");

fn site_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/site")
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
    async fn start(dir: &Path) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut cmd = Command::new(BIN);
        cmd.arg("--cwd")
            .arg(dir)
            .args(["dev", "--port", &port.to_string()]);
        let mut child = cmd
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

fn json_subset(want: &Value, got: &Value) -> bool {
    match (want, got) {
        (Value::Object(w), Value::Object(g)) => w
            .iter()
            .all(|(k, v)| g.get(k).is_some_and(|gv| json_subset(v, gv))),
        _ => want == got,
    }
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

async fn send(server: &DevServer, req: &Value) -> (u16, String) {
    let method = reqwest::Method::from_bytes(req["method"].as_str().unwrap().as_bytes()).unwrap();
    let url = format!("{}{}", server.base, req["path"].as_str().unwrap());
    let res = reqwest::Client::new()
        .request(method, url)
        .send()
        .await
        .unwrap();
    (res.status().as_u16(), res.text().await.unwrap_or_default())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_documentation_site_serves_its_pages_and_schemas() {
    let dir = std::env::temp_dir().join(format!("blok-docs-site-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy_dir(&site_dir(), &dir);
    blokctl(&dir, &["check"]);
    blokctl(&dir, &["doctor"]);
    blokctl(&dir, &["doctor", "--reuse"]);
    let smoke: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("smoke.json")).unwrap()).unwrap();
    let server = DevServer::start(&dir).await;
    for req in smoke["requests"].as_array().unwrap() {
        let (status, text) = send(&server, req).await;
        assert!(
            answers_as_expected(req, status, &text),
            "{req} answered {status} {text}\nServer log:\n{}",
            server.log.lock().unwrap()
        );
    }
    drop(server);
    let _ = std::fs::remove_dir_all(&dir);
}
