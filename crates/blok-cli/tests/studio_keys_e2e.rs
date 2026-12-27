//! `blokctl studio keys` (BLOK-454) against a real `blokctl serve --studio` with no other sign-in:
//! a key made in the terminal opens Studio, and stops the moment it is cancelled there.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");

struct Server {
    child: Child,
    base: String,
    root: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn blokctl(root: &Path) -> Command {
    let mut command = Command::new(BIN);
    command.current_dir(root);
    for name in ["DATABASE_URL", "BLOK_JWT_SECRET", "BLOK_JWT_JWKS_URL"] {
        command.env_remove(name);
    }
    command
}

fn keys(root: &Path, args: &[&str]) -> (bool, String) {
    let output = blokctl(root).args(["studio", "keys"]).args(args).output();
    let output = output.unwrap();
    let said = if output.status.success() {
        output.stdout
    } else {
        output.stderr
    };
    (output.status.success(), String::from_utf8(said).unwrap())
}

async fn serve() -> Server {
    let root = std::env::temp_dir().join(format!("blok-keys-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let config = r#"{ "name": "shop", "version": "1.0.0", "runtimes": {} }"#;
    std::fs::write(root.join("blok.json"), config).unwrap();
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port().to_string();
    drop(free);
    let child = blokctl(&root)
        .args(["serve", "--studio", "--host", "127.0.0.1", "--port", &port])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let server = Server { child, base, root };
    for _ in 0..300 {
        let ready = Client::new().get(format!("{}/ready", server.base));
        if ready.send().await.is_ok_and(|r| r.status().is_success()) {
            return server;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the server did not answer");
}

#[tokio::test]
async fn a_key_of_the_terminal_opens_studio_until_it_is_cancelled() {
    let server = serve().await;
    let root = &server.root;
    let made = keys(
        root,
        &["add", "--name", "Ana", "--can", "operate", "--json"],
    );
    let made: Value = serde_json::from_str(&made.1).unwrap();
    let secret = made["secret"].as_str().unwrap();
    let id = made["key"]["id"].as_str().unwrap();
    assert_eq!(made["key"]["can"], json!(["see", "operate"]));

    let client = Client::new();
    let sign_in = client.post(format!("{}/__blok/api/v1/session", server.base));
    let answer = sign_in
        .json(&json!({ "key": secret }))
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status(), StatusCode::NO_CONTENT);
    let cookie = answer.headers()["set-cookie"].to_str().unwrap();
    // On this machine Studio is plain HTTP, where a browser may refuse a `Secure` cookie.
    assert!(cookie.contains("HttpOnly") && !cookie.contains("Secure"));
    let session = cookie.split(';').next().unwrap().to_owned();
    let runs = || async {
        let ask = client.get(format!("{}/__blok/api/v1/runs", server.base));
        ask.header("cookie", &session)
            .send()
            .await
            .unwrap()
            .status()
    };
    assert_eq!(runs().await, StatusCode::OK);

    let (_, listed) = keys(root, &["ls"]);
    assert!(listed.contains(id) && listed.contains("Ana"), "{listed}");
    assert!(listed.contains("90 days left"), "{listed}");
    assert!(!listed.contains(secret), "{listed}");
    let kept = std::fs::read(root.join(".blok/dev.sqlite")).unwrap();
    let wal = std::fs::read(root.join(".blok/dev.sqlite-wal")).unwrap_or_default();
    let holds = |bytes: &[u8]| bytes.windows(secret.len()).any(|w| w == secret.as_bytes());
    assert!(
        !holds(&kept) && !holds(&wal),
        "the key itself is in the database"
    );

    assert!(keys(root, &["rm", id]).0);
    assert_eq!(runs().await, StatusCode::UNAUTHORIZED);
    assert!(!keys(root, &["rm", id]).0);
    let (made, why) = keys(root, &["add", "--name", "Bia", "--can", "everything"]);
    assert!(
        !made && why.contains("see, seeValues, operate, edit, seeTables"),
        "{why}"
    );
}
