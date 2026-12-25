//! `blokctl serve` keeps its own secrets from the code it runs (BLOK-370): a handler has the server's
//! user, and must find them neither in its environment nor in the server's `/proc` files.
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::os::unix::fs::{MetadataExt, PermissionsExt, chown};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use blok_cli::{Cli, execute_cli};
use blok_domain::HostOs;
use blok_engine::FakeBinaryProbe;
use clap::Parser;
use serde_json::{Value, json};

const SECRET: &str = "secrets-test-0123456789abcdef-0123";
/// `nobody`: root reads every process, so a test run as root starts the server as someone else.
const NOBODY: u32 = 65_534;

/// Tries what a handler could: its own environment, its parent's, and its parent's memory.
const SPY: &str = r#"import fs from "node:fs";
const tryRead = (f) => {
  try { return f(); } catch (e) { return e.code; }
};
export default async function execute() {
  const parent = `/proc/${process.ppid}`;
  return {
    own: process.env.BLOK_JWT_SECRET ?? "none",
    environ: tryRead(() => String(fs.readFileSync(`${parent}/environ`).includes("BLOK_JWT_SECRET"))),
    memory: tryRead(() => { fs.closeSync(fs.openSync(`${parent}/mem`, "r")); return "open"; }),
  };
}
"#;

async fn project(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).unwrap();
    let probe = FakeBinaryProbe::new(HostOs::Linux).with_binary("node", "22.0.0");
    for args in [
        vec!["blokctl", "init", ".", "--runtimes", "runtime.nodejs"],
        vec![
            "blokctl",
            "new",
            "node",
            "test/spy@1",
            "--runtime",
            "nodejs",
        ],
    ] {
        execute_cli(Cli::parse_from(args), dir, &probe)
            .await
            .unwrap();
    }
    let node = dir.join("nodes/v1/spy");
    let contract = node.join("spy.contract.json");
    let mut doc: Value = serde_json::from_slice(&std::fs::read(&contract).unwrap()).unwrap();
    let text = json!({ "type": "string" });
    doc["input"] = json!({ "type": "object", "properties": {}, "additionalProperties": false });
    doc["output"] = json!({
        "type": "object",
        "properties": { "own": text, "environ": text, "memory": text },
        "additionalProperties": false
    });
    std::fs::write(&contract, doc.to_string()).unwrap();
    std::fs::write(node.join("spy.mjs"), SPY).unwrap();
    let flow = dir.join("workflows/v1/spy");
    std::fs::create_dir_all(&flow).unwrap();
    let route = json!({
        "name": "spy", "version": "1.0.0",
        "trigger": { "http": { "method": "GET", "path": "/spy" } },
        "steps": [{ "name": "spy", "node": "test/spy@1", "inputs": {} }],
        "result": "${spy}"
    });
    std::fs::write(flow.join("spy.json"), route.to_string()).unwrap();
}

/// Gives `path` and all under it to `nobody`.
fn give_away(path: &Path) {
    chown(path, Some(NOBODY), Some(NOBODY)).unwrap();
    if path.is_dir() {
        for entry in std::fs::read_dir(path).unwrap() {
            give_away(&entry.unwrap().path());
        }
    }
}

fn serve(dir: &Path, port: u16) -> Child {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_blokctl"));
    cmd.arg("--cwd")
        .arg(dir)
        .args(["serve", "--host", "127.0.0.1", "--port", &port.to_string()])
        .arg("--db")
        .arg(format!(
            "sqlite://{}?mode=rwc",
            dir.join("app.sqlite").display()
        ))
        .env("BLOK_JWT_SECRET", SECRET)
        .env("HOME", dir)
        .env_remove("DATABASE_URL")
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(dir.join("serve.log")).unwrap());
    if std::fs::metadata("/proc/self").unwrap().uid() == 0 {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        give_away(dir);
        cmd.uid(NOBODY).gid(NOBODY);
    }
    cmd.spawn().unwrap()
}

#[tokio::test]
async fn a_handler_finds_the_servers_secrets_nowhere() {
    let dir = std::env::temp_dir().join(format!("blok-cli-serve-secrets-{}", std::process::id()));
    project(&dir).await;
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .unwrap()
        .port();
    let mut child = serve(&dir, port);
    let log = || std::fs::read_to_string(dir.join("serve.log")).unwrap_or_default();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let get = |path: &str| http.get(format!("http://127.0.0.1:{port}{path}")).send();

    let deadline = Instant::now() + Duration::from_mins(1);
    while !get("/health").await.is_ok_and(|r| r.status().is_success()) {
        let gone = child.try_wait().unwrap().is_some();
        assert!(
            !gone && Instant::now() < deadline,
            "never healthy:\n{}",
            log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let found = get("/spy").await.unwrap().text().await.unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    let found: Value = serde_json::from_str(&found).unwrap();
    assert_eq!(
        found,
        json!({ "own": "none", "environ": "EACCES", "memory": "EACCES" }),
        "{}",
        log()
    );
    let _ = std::fs::remove_dir_all(&dir);
}
