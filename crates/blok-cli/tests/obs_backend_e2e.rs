//! `blokctl obs add metrics|logging|alerting --backend blok` (CLOUD-200) on a real `blokctl serve
//! --workers`: the app's own series and log lines answer Studio's API to a `blok:studio` token
//! alone, a rule that holds delivers its alert through the app's notify workflow, a silence mutes
//! it, and a restart keeps all of it.
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::State;
use axum::routing::post;
use blok_cli::{Cli, execute_cli};
use blok_triggers::SystemBinaryProbe;
use clap::Parser;
use reqwest::StatusCode;
use serde_json::{Value, json};

const SECRET: &str = "obs-backend-test-secret-0123456789ab";

const GREET: &str = r#"export default async function execute(input) {
  console.log("greeting", input.name);
  if (input.name === "boom") throw new Error("exploded");
  return { greeting: `Hello, ${input.name}!` };
}
"#;

async fn blokctl(dir: &Path, args: &[&str]) {
    let cli = Cli::parse_from([&["blokctl"], args].concat());
    execute_cli(cli, dir, &SystemBinaryProbe::new())
        .await
        .unwrap_or_else(|err| panic!("blokctl {args:?}: {err:?}"));
}

/// The on-call endpoint: keeps the alerts it was sent.
async fn on_call() -> (String, Arc<Mutex<Vec<Value>>>) {
    let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
    let app = Router::new()
        .route(
            "/alerts",
            post(
                |State(seen): State<Arc<Mutex<Vec<Value>>>>, body: axum::Json<Value>| async move {
                    seen.lock().unwrap().push(body.0);
                },
            ),
        )
        .with_state(Arc::clone(&seen));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    (format!("http://{addr}/alerts"), seen)
}

/// One `blokctl serve --workers` process, killed on drop.
struct App {
    child: Child,
    base: String,
    log: PathBuf,
    http: reqwest::Client,
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl App {
    async fn serve(dir: &Path, log: &str) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let log = dir.join(log);
        let dsn = format!("sqlite://{}?mode=rwc", dir.join("app.sqlite").display());
        let child = Command::new(env!("CARGO_BIN_EXE_blokctl"))
            .arg("--cwd")
            .arg(dir)
            .args(["serve", "--host", "127.0.0.1", "--port", &port.to_string()])
            .args(["--db", &dsn, "--workers", "--studio"])
            .env("BLOK_JWT_SECRET", SECRET)
            // The on-call endpoint is on this machine.
            .env("BLOK_HTTP_ALLOW_PRIVATE", "1")
            .env_remove("BLOK_OBSERVABILITY_DIR")
            .env_remove("DATABASE_URL")
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        let app = Self {
            child,
            base: format!("http://127.0.0.1:{port}"),
            log,
            http: reqwest::Client::new(),
        };
        app.until("the app is up", async || {
            let health = app.http.get(format!("{}/health", app.base)).send().await;
            health.is_ok_and(|r| r.status().is_success())
        })
        .await;
        app
    }

    async fn until(&self, what: &str, ok: impl AsyncFn() -> bool) {
        let deadline = Instant::now() + Duration::from_mins(1);
        while Instant::now() < deadline {
            if ok().await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let log = std::fs::read_to_string(&self.log).unwrap_or_default();
        panic!("never: {what}\n{log}");
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let claims = json!({ "sub": "ops", "scope": "blok:studio", "exp": 4_102_444_800_u64 });
        self.http
            .request(method, format!("{}/__blok/api{path}", self.base))
            .bearer_auth(blok_http::sign_jwt_hs256(SECRET.as_bytes(), &claims))
    }

    async fn get(&self, path: &str) -> (StatusCode, Value) {
        let answer = self
            .request(reqwest::Method::GET, path)
            .send()
            .await
            .unwrap();
        (answer.status(), answer.json().await.unwrap_or_default())
    }

    /// The messages a log search finds.
    async fn lines(&self, search: &str) -> Vec<Value> {
        let (_, body) = self.get(&format!("/logs/search?{search}")).await;
        body["lines"].as_array().cloned().unwrap_or_default()
    }

    async fn hello(&self, name: &str) -> StatusCode {
        let request = self.http.post(format!("{}/hello", self.base));
        let answer = request.json(&json!({ "name": name })).send().await.unwrap();
        answer.status()
    }

    fn stop(mut self) {
        let pid = self.child.id().to_string();
        let sent = Command::new("kill").args(["-TERM", &pid]).status().unwrap();
        assert!(sent.success());
        let status = tokio::task::block_in_place(|| self.child.wait()).unwrap();
        assert!(status.success());
    }
}

/// An app whose one rule holds while it runs, delivered to `url`.
async fn project(url: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    blokctl(at, &["init", ".", "--runtimes", "runtime.nodejs"]).await;
    let notify = format!("webhooks:{url}");
    blokctl(at, &["obs", "add", "logging", "--backend", "blok"]).await;
    let alerting = ["obs", "add", "alerting", "--backend", "blok", "--notify"];
    blokctl(at, &[&alerting[..], &[&notify]].concat()).await;
    let secret = "secret=whsec_b2JzLWJhY2tlbmQtdGVzdA==";
    let connection = ["connection", "add", "webhooks", "--name", "webhooks"];
    blokctl(at, &[&connection[..], &["--field", secret]].concat()).await;
    std::fs::write(at.join("nodes/v1/greet/greet.mjs"), GREET).unwrap();
    let rules = json!({
        "defaults": { "interval": "1s", "notify": [{ "via": "webhooks", "url": url }] },
        "groups": [{ "name": "app", "rules": [{
            "alert": "AppIsUp", "expr": "up == 1", "severity": "info",
            "annotations": { "summary": "{{ $labels.job }} runs" }
        }] }]
    });
    std::fs::write(at.join("alerts/rules.json"), rules.to_string()).unwrap();
    dir
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_keeps_its_metrics_and_logs_and_delivers_its_alerts() {
    let (url, seen) = on_call().await;
    let dir = project(&url).await;
    let app = App::serve(dir.path(), "serve-1.log").await;

    let open = app.http.get(format!("{}/__blok/api/alerts", app.base));
    assert_eq!(open.send().await.unwrap().status(), 401);
    assert_eq!(app.hello("ana").await, 200);
    assert_eq!(app.hello("boom").await, 500);

    app.until("the metrics answer", async || {
        let (status, body) = app.get("/metrics/query?query=up").await;
        status == 200 && body["data"]["result"][0]["value"][1] == "1"
    })
    .await;
    assert_eq!(app.get("/metrics/query?query=up%7B").await.0, 400);
    app.until("the handler's line and the failure are found", async || {
        let printed = app.lines("q=greeting").await;
        let failed = app.lines("q=exploded&level=error").await;
        printed.len() == 2 && !failed.is_empty()
    })
    .await;
    let failed = app.lines("q=exploded&level=error").await;
    assert_eq!(failed[0]["labels"]["source"], "blokctl", "{failed:?}");
    let (status, counted) = app.get("/logs/count?q=greeting&by=source&step=3600").await;
    assert_eq!(status, 200, "{counted}");
    let handler = &counted["data"]["result"][0];
    assert_eq!(handler["metric"]["source"], "handler", "{counted}");
    assert_eq!(app.get("/logs/count?step=soon").await.0, 400);

    app.until("the alert is delivered", async || {
        !seen.lock().unwrap().is_empty()
    })
    .await;
    let sent = seen.lock().unwrap()[0].clone();
    assert_eq!(sent["event"], "alert.firing", "{sent}");
    assert_eq!(sent["data"]["alert"], "AppIsUp", "{sent}");

    let silence = json!({ "matchers": [{ "name": "alertname", "value": "AppIsUp" }] });
    let made = app.request(reqwest::Method::POST, "/alerts/silences");
    let made = made.json(&silence).send().await.unwrap();
    assert_eq!(made.status(), 201);
    let made: Value = made.json().await.unwrap();
    assert_eq!(made["createdBy"], "ops", "{made}");
    let (_, listed) = app.get("/alerts").await;
    assert_eq!(listed["alerts"][0]["silencedBy"][0], made["id"], "{listed}");
    app.stop();

    // Another process on the same folder and database: the lines, the alert and its silence are
    // there, and the alert already sent is not sent again.
    let app = App::serve(dir.path(), "serve-2.log").await;
    app.until("the lines are back", async || {
        app.lines("q=greeting").await.len() == 2
    })
    .await;
    app.until("the alert is evaluated again", async || {
        let (_, now) = app.get("/alerts").await;
        now["alerts"][0]["lastSeenAt"].as_i64() > listed["alerts"][0]["lastSeenAt"].as_i64()
    })
    .await;
    let (_, now) = app.get("/alerts").await;
    assert_eq!(now["alerts"][0]["silencedBy"][0], made["id"], "{now}");
    assert_eq!(seen.lock().unwrap().len(), 1);
    app.stop();
}
