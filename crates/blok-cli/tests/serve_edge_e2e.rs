//! `blokctl serve` as a real process with `"edge": { "behindProxy": true }` (CLOUD-50): the edge takes
//! serve's port for every host, the origin lock still holds behind it, and SIGTERM lets a request in
//! flight finish through both.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use blok_cli::{Cli, execute_cli};
use blok_domain::HostOs;
use blok_engine::FakeBinaryProbe;
use clap::Parser;
use serde_json::{Value, json};

async fn project(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).unwrap();
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("bun", "1.4.5");
    for args in [
        vec!["blokctl", "init", ".", "--runtimes", "runtime.bun"],
        vec!["blokctl", "new", "node", "test/slow@1", "--runtime", "bun"],
    ] {
        execute_cli(Cli::parse_from(args), dir, &probe)
            .await
            .unwrap();
    }
    let node = dir.join("nodes/v1/slow");
    let contract = node.join("slow.contract.json");
    let mut doc: Value = serde_json::from_slice(&std::fs::read(&contract).unwrap()).unwrap();
    let object = |properties: Value| json!({ "type": "object", "properties": properties, "additionalProperties": false });
    doc["input"] = object(json!({}));
    doc["output"] = object(json!({ "for": { "type": "string" } }));
    std::fs::write(&contract, doc.to_string()).unwrap();
    std::fs::write(
        node.join("slow.ts"),
        "export default async function execute() {\n  await Bun.sleep(1500);\n  return { for: \"it\" };\n}\n",
    )
    .unwrap();
    let flow = dir.join("workflows/v1/slow");
    std::fs::create_dir_all(&flow).unwrap();
    let route = json!({
        "name": "slow", "version": "1.0.0",
        "trigger": { "http": { "method": "GET", "path": "/slow" } },
        "steps": [{ "name": "slow", "node": "test/slow@1", "inputs": {} }],
        "result": { "waited": "${slow.for}", "ip": "${request.ip}" }
    });
    std::fs::write(flow.join("slow.json"), route.to_string()).unwrap();
    let files = dir.join("workflows/v1/files");
    std::fs::create_dir_all(&files).unwrap();
    let route = json!({
        "name": "files", "version": "1.0.0",
        "trigger": { "http": { "method": "GET", "path": "/files/:name" } },
        "steps": [{ "name": "now", "node": "time/now@1", "inputs": {} }],
        "result": { "name": "${request.params.name}", "path": "${request.path}", "q": "${request.query.q}" }
    });
    std::fs::write(files.join("files.json"), route.to_string()).unwrap();
    let manifest = dir.join("blok.json");
    let mut doc: Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    doc["edge"] = json!({ "behindProxy": true, "drainTimeout": "10s" });
    std::fs::write(&manifest, doc.to_string()).unwrap();
}

fn serve(dir: &Path, port: u16) -> Child {
    Command::new(env!("CARGO_BIN_EXE_blokctl"))
        .arg("--cwd")
        .arg(dir)
        .args(["serve", "--host", "127.0.0.1", "--port", &port.to_string()])
        .args([
            "--db",
            &format!("sqlite://{}?mode=rwc", dir.join("app.sqlite").display()),
        ])
        .env("BLOK_JWT_SECRET", "edge-test-secret-0123456789abcdef")
        .env("BLOK_ORIGIN_SECRET", "the-edge-secret")
        .env("BLOK_DEPLOY_ID", "dep_7")
        .env_remove("DATABASE_URL")
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(dir.join("serve.log")).unwrap())
        .spawn()
        .unwrap()
}

#[tokio::test]
async fn the_edge_behind_a_proxy_takes_serves_port_and_drains_before_the_app() {
    let dir = std::env::temp_dir().join(format!("blok-cli-serve-edge-{}", std::process::id()));
    project(&dir).await;
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .unwrap()
        .port();
    let mut child = serve(&dir, port);
    let log = || std::fs::read_to_string(dir.join("serve.log")).unwrap_or_default();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let get = |path: &str| {
        http.get(format!("http://127.0.0.1:{port}{path}"))
            .header("host", "10.1.2.3")
    };

    // A platform's probe: any host, no secret.
    let deadline = Instant::now() + Duration::from_mins(1);
    while !get("/health")
        .send()
        .await
        .is_ok_and(|r| r.status().is_success())
    {
        let gone = child.try_wait().unwrap().is_some();
        assert!(
            !gone && Instant::now() < deadline,
            "never healthy:\n{}",
            log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // The edge calls the app from loopback, which must not pass for a local caller.
    let refused = get("/slow").send().await.unwrap();
    assert_eq!(refused.status(), 403, "{}", log());
    // Every answer names the deploy that gave it, the probe of a load balancer too (BLOK-357).
    for path in ["/health", "/ready", "/slow", "/no"] {
        let named = get(path).send().await.unwrap();
        assert_eq!(named.headers()["x-blok-deploy"], "dep_7", "{path}");
    }

    // A proxy on the way made a plain slash of the encoded one: the edge says how it was (CLOUD-422).
    let from_edge = |path: &str| get(path).header("x-blok-origin", "the-edge-secret");
    let file = from_edge("/files/a/b%20c?q=1%2F2")
        .header("x-blok-path", "/files/a%2Fb%20c")
        .send()
        .await
        .unwrap();
    assert_eq!(file.status(), 200, "{}", log());
    let body: Value = file.json().await.unwrap();
    assert_eq!(
        body,
        json!({ "name": "a/b c", "path": "/files/a%2Fb%20c", "q": "1/2" })
    );
    let other = from_edge("/files/a/b").header("x-blok-path", "/files/z");
    assert_eq!(other.send().await.unwrap().status(), 404);

    let request = get("/slow")
        .header("x-blok-origin", "the-edge-secret")
        .header("cf-connecting-ip", "198.51.100.7")
        .send();
    let in_flight = tokio::spawn(request);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let pid = child.id().to_string();
    let killed = Command::new("kill").args(["-TERM", &pid]).status().unwrap();
    assert!(killed.success());
    let answer = in_flight.await.unwrap().unwrap();
    assert_eq!(answer.status(), 200, "{}", log());
    let body: Value = answer.json().await.unwrap();
    assert_eq!(body, json!({ "waited": "it", "ip": "198.51.100.7" }));
    assert!(child.wait().unwrap().success(), "{}", log());
    let _ = std::fs::remove_dir_all(&dir);
}
