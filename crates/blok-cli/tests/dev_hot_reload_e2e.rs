//! `blokctl dev` picks up edits without a restart.
//!
//! Starts the real `blokctl dev` binary on a temporary project with a Go node and a Ruby node,
//! edits both handlers and gets the new output from the same server process. A broken edit of
//! each keeps the previous version serving, a broken workflow is reported without dropping the
//! server, and a new workflow file adds its route. Runs when `go` and a Ruby >= 3.2 (what
//! `blokctl dev` requires for `runtime.ruby`) are installed; skipped otherwise, unless
//! `BLOK_POLYGLOT_REQUIRE` names `go` or `ruby` (or says `all`).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");
const FIRST_BUILD: Duration = Duration::from_mins(3);
const RELOAD: Duration = Duration::from_mins(1);

fn go_handler(echo: &str) -> String {
    format!(
        "package handler\n\nfunc Execute(input map[string]any, ctx map[string]any) (any, error) {{\n\treturn map[string]any{{\"ok\": true, \"echo\": \"{echo}\"}}, nil\n}}\n"
    )
}

fn ruby_handler(echo: &str) -> String {
    format!("def execute(input, ctx)\n  {{ \"ok\" => true, \"echo\" => \"{echo}\" }}\nend\n")
}

/// The PATH `blokctl dev` needs: one whose `ruby` is >= 3.2 (the macOS system Ruby is 2.6, so
/// Homebrew's keg-only Ruby is tried too). `None` when no such Ruby or no `go` is installed.
fn toolchain_path() -> Option<String> {
    let path = std::env::var("PATH").unwrap_or_default();
    let go_ok = Command::new("go")
        .arg("version")
        .output()
        .is_ok_and(|o| o.status.success());
    let candidates = [
        None,
        Some(PathBuf::from("/opt/homebrew/opt/ruby/bin")),
        Some(PathBuf::from("/usr/local/opt/ruby/bin")),
    ];
    let ruby_dir = candidates.into_iter().find(|dir| {
        let ruby = dir
            .as_ref()
            .map_or_else(|| PathBuf::from("ruby"), |d| d.join("ruby"));
        Command::new(ruby)
            .args([
                "-e",
                "exit(Gem::Version.new(RUBY_VERSION) >= Gem::Version.new('3.2') ? 0 : 1)",
            ])
            .output()
            .is_ok_and(|o| o.status.success())
    })?;
    go_ok.then(|| match ruby_dir {
        Some(dir) => format!("{}:{path}", dir.display()),
        None => path,
    })
}

fn blokctl(dir: &Path, args: &[&str]) {
    let out = Command::new(BIN)
        .arg("--cwd")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "blokctl {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A running `blokctl dev` with its stderr collected.
struct DevServer {
    child: Child,
    log: Arc<Mutex<String>>,
    base: String,
    http: reqwest::Client,
}

impl Drop for DevServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl DevServer {
    fn start(dir: &Path, path_env: &str) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut child = Command::new(BIN)
            .arg("--cwd")
            .arg(dir)
            .args(["dev", "--port", &port.to_string(), "--memory"])
            .env("PATH", path_env)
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
        Self {
            child,
            log,
            base: format!("http://127.0.0.1:{port}"),
            http: reqwest::Client::new(),
        }
    }

    fn log(&self) -> String {
        self.log.lock().unwrap().clone()
    }

    fn assert_still_running(&mut self) {
        assert!(
            self.child.try_wait().unwrap().is_none(),
            "blokctl dev exited:\n{}",
            self.log()
        );
    }

    async fn call(&self, route: &str) -> Option<Value> {
        let res = self
            .http
            .post(format!("{}{route}", self.base))
            .json(&json!({}))
            .send()
            .await
            .ok()?;
        if !res.status().is_success() {
            return None;
        }
        res.json().await.ok()
    }

    /// Calls `route` until it answers `echo`, or fails with the server log.
    async fn wait_for_echo(&self, route: &str, echo: &str, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let mut last = None;
        while Instant::now() < deadline {
            last = self.call(route).await;
            if last.as_ref().is_some_and(|out| out["echo"] == echo) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        panic!(
            "{route} never answered {echo:?} (last: {last:?}). Server log:\n{}",
            self.log()
        );
    }

    async fn wait_for_log(&self, needle: &str, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.log().contains(needle) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!(
            "server never logged {needle:?}. Server log:\n{}",
            self.log()
        );
    }
}

#[tokio::test]
async fn dev_server_hot_reloads_go_and_ruby_edits_without_restart() {
    let Some(path_env) = toolchain_path() else {
        let required = ["go", "ruby"]
            .into_iter()
            .any(blok_triggers::polyglot_required);
        assert!(
            !required,
            "go and ruby are required by BLOK_POLYGLOT_REQUIRE but `go` or a Ruby >= 3.2 is missing"
        );
        eprintln!("skip: needs `go` and a Ruby >= 3.2");
        return;
    };
    let dir = std::env::temp_dir().join(format!("blok-dev-hot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    blokctl(&dir, &["init", "."]);
    blokctl(&dir, &["new", "node", "demo/gohi@1", "--runtime", "go"]);
    blokctl(&dir, &["new", "node", "demo/rbhi@1", "--runtime", "ruby"]);
    blokctl(&dir, &["new", "workflow", "go-hi", "--node", "demo/gohi@1"]);
    blokctl(&dir, &["new", "workflow", "rb-hi", "--node", "demo/rbhi@1"]);
    let go_file = dir.join("nodes/v1/gohi/gohi.go");
    let rb_file = dir.join("nodes/v1/rbhi/rbhi.rb");
    std::fs::write(&go_file, go_handler("go v1")).unwrap();
    std::fs::write(&rb_file, ruby_handler("ruby v1")).unwrap();

    let mut dev = DevServer::start(&dir, &path_env);
    dev.wait_for_echo("/go-hi", "go v1", FIRST_BUILD).await;
    dev.wait_for_echo("/rb-hi", "ruby v1", RELOAD).await;

    // 1. Edit both handlers: the same server answers with the new code.
    std::fs::write(&go_file, go_handler("go v2, edited live")).unwrap();
    std::fs::write(&rb_file, ruby_handler("ruby v2, edited live")).unwrap();
    dev.wait_for_echo("/go-hi", "go v2, edited live", RELOAD)
        .await;
    dev.wait_for_echo("/rb-hi", "ruby v2, edited live", RELOAD)
        .await;
    dev.assert_still_running();

    // 2. Break both: the errors point at the user's files and v2 keeps serving.
    std::fs::write(
        &go_file,
        go_handler("go v3").replace("return map", "return map map"),
    )
    .unwrap();
    std::fs::write(
        &rb_file,
        "def execute(input, ctx)\n  { \"ok\" => true\nend\n",
    )
    .unwrap();
    dev.wait_for_log(
        "runtime.go reload failed, still serving the last good build",
        RELOAD,
    )
    .await;
    dev.wait_for_log(
        "runtime.ruby reload failed, still serving the last good build",
        RELOAD,
    )
    .await;
    let log = dev.log();
    assert!(log.contains(&format!("{}:4", go_file.display())), "{log}");
    assert!(log.contains(&format!("{}:", rb_file.display())), "{log}");
    assert_eq!(
        dev.call("/go-hi").await.unwrap()["echo"],
        "go v2, edited live"
    );
    assert_eq!(
        dev.call("/rb-hi").await.unwrap()["echo"],
        "ruby v2, edited live"
    );

    // 3. A broken workflow is reported like `blokctl check` and the server keeps its routes.
    let wf_dir = dir.join("workflows/v1/go-hello");
    std::fs::create_dir_all(&wf_dir).unwrap();
    let workflow = std::fs::read_to_string(dir.join("workflows/v1/go-hi/go-hi.json"))
        .unwrap()
        .replace("/go-hi", "/go-hello")
        .replace("\"go-hi\"", "\"go-hello\"");
    std::fs::write(
        wf_dir.join("go-hello.json"),
        workflow.replace("demo/gohi@1", "demo/missing@1"),
    )
    .unwrap();
    dev.wait_for_log("reload failed, still serving the previous version", RELOAD)
        .await;
    assert!(dev.log().contains("demo/missing@1"), "{}", dev.log());
    assert!(dev.call("/go-hello").await.is_none());
    assert_eq!(
        dev.call("/go-hi").await.unwrap()["echo"],
        "go v2, edited live"
    );

    // 4. Fix the workflow and both handlers: the new route and the new code go live together.
    std::fs::write(wf_dir.join("go-hello.json"), workflow).unwrap();
    std::fs::write(&go_file, go_handler("go v3")).unwrap();
    std::fs::write(&rb_file, ruby_handler("ruby v3")).unwrap();
    dev.wait_for_echo("/go-hello", "go v3", RELOAD).await;
    dev.wait_for_echo("/go-hi", "go v3", RELOAD).await;
    dev.wait_for_echo("/rb-hi", "ruby v3", RELOAD).await;
    dev.assert_still_running();

    drop(dev);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A template (`templates/`), a query (`queries/`) or a schema (`schemas/`) is read when the
/// engine is built: editing one reloads it like a workflow edit (BLOK-39).
#[tokio::test]
async fn dev_server_reloads_an_edited_template() {
    let dir = std::env::temp_dir().join(format!("blok-dev-template-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("workflows/v1/hi")).unwrap();
    std::fs::create_dir_all(dir.join("templates")).unwrap();
    blokctl(&dir, &["init", "."]);
    let template = dir.join("templates/hi.txt");
    std::fs::write(&template, "v1 {{name}}").unwrap();
    let workflow = json!({
        "$schema": "../../../.blok/project-workflow.schema.json",
        "name": "hi",
        "version": "1.0.0",
        "trigger": { "http": { "method": "POST", "path": "/hi" } },
        "steps": [{
            "name": "body",
            "node": "render/template@1",
            "inputs": { "template": "hi.txt", "data": { "name": "dev" } }
        }],
        "result": { "echo": "${body.text}" }
    });
    std::fs::write(
        dir.join("workflows/v1/hi/hi.json"),
        serde_json::to_string_pretty(&workflow).unwrap(),
    )
    .unwrap();
    blokctl(&dir, &["check"]);

    let path = std::env::var("PATH").unwrap_or_default();
    let mut dev = DevServer::start(&dir, &path);
    dev.wait_for_echo("/hi", "v1 dev", FIRST_BUILD).await;
    std::fs::write(&template, "v2, edited live {{name}}").unwrap();
    dev.wait_for_echo("/hi", "v2, edited live dev", RELOAD)
        .await;
    dev.assert_still_running();
    drop(dev);
    let _ = std::fs::remove_dir_all(&dir);
}

fn write_workflow(dir: &Path, name: &str, route: &str, steps: &Value, result: &Value) {
    let doc = json!({
        "$schema": "../../../.blok/project-workflow.schema.json",
        "name": name,
        "version": "1.0.0",
        "trigger": { "http": { "method": "POST", "path": route } },
        "steps": steps,
        "result": result
    });
    let file = dir.join(format!("workflows/v1/{name}/{name}.json"));
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
}

/// `inner` answers `echo` through a `data/map@1` step.
fn write_inner(dir: &Path, echo: &str) {
    write_workflow(
        dir,
        "inner",
        "/inner",
        &json!([{ "name": "say", "node": "data/map@1", "inputs": { "echo": echo } }]),
        &json!({ "echo": "${say.echo}" }),
    );
}

impl DevServer {
    async fn status(&self, route: &str) -> u16 {
        self.http
            .post(format!("{}{route}", self.base))
            .json(&json!({}))
            .send()
            .await
            .map_or(0, |res| res.status().as_u16())
    }

    async fn wait_for_status(&self, route: &str, status: u16, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.status(route).await == status {
                return;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        panic!(
            "{route} never answered {status}. Server log:\n{}",
            self.log()
        );
    }
}

/// A workflow edit reloads only the edited workflows and their callers (BLOK-181): the caller
/// of an edited sub-workflow answers the new version, a route moves, a deleted file's route is
/// gone, and a contract edit still rebuilds the whole engine.
#[tokio::test]
async fn dev_server_reloads_only_the_edited_workflows() {
    let dir = std::env::temp_dir().join(format!("blok-dev-workflow-edit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    blokctl(&dir, &["init", "."]);
    write_inner(&dir, "v1");
    let calls_inner = json!([{ "name": "in", "node": "workflows/inner@1", "inputs": {} }]);
    write_workflow(
        &dir,
        "outer",
        "/outer",
        &calls_inner,
        &json!({ "echo": "${in.echo}" }),
    );
    let say =
        |echo: &str| json!([{ "name": "say", "node": "data/map@1", "inputs": { "echo": echo } }]);
    write_workflow(
        &dir,
        "other",
        "/other",
        &say("other"),
        &json!({ "echo": "${say.echo}" }),
    );
    blokctl(&dir, &["check"]);

    let path = std::env::var("PATH").unwrap_or_default();
    let mut dev = DevServer::start(&dir, &path);
    dev.wait_for_echo("/outer", "v1", FIRST_BUILD).await;

    write_inner(&dir, "v2");
    dev.wait_for_echo("/outer", "v2", RELOAD).await;
    dev.wait_for_echo("/inner", "v2", RELOAD).await;

    write_workflow(
        &dir,
        "other",
        "/moved",
        &say("moved"),
        &json!({ "echo": "${say.echo}" }),
    );
    dev.wait_for_echo("/moved", "moved", RELOAD).await;
    assert_eq!(dev.status("/other").await, 404);

    std::fs::remove_dir_all(dir.join("workflows/v1/other")).unwrap();
    dev.wait_for_status("/moved", 404, RELOAD).await;
    dev.wait_for_echo("/outer", "v2", RELOAD).await;
    let log = dev.log();
    assert!(log.contains("edited workflow file(s)"), "{log}");
    assert!(
        !log.contains(" workflow(s) ("),
        "a full rebuild ran:\n{log}"
    );

    // A contract edit rebuilds the engine.
    let contract = dir.join("nodes/v1/greet/greet.contract.json");
    let text = std::fs::read_to_string(&contract).unwrap();
    std::fs::write(&contract, format!("{text}\n")).unwrap();
    dev.wait_for_log(" workflow(s) (", RELOAD).await;
    dev.wait_for_echo("/outer", "v2", RELOAD).await;
    dev.assert_still_running();
    drop(dev);
    let _ = std::fs::remove_dir_all(&dir);
}
