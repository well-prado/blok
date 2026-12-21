//! `blokctl objects serve` killed with SIGKILL in the middle of uploads, again and again
//! (CLOUD-18): every acknowledged object is there and whole, and whatever can be read is an
//! object some client sent, never a part of one.
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    clippy::manual_assert_eq
)]

use std::collections::BTreeSet;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use reqwest::Method;

#[path = "support/s3.rs"]
mod client;
use client::{Client, bytes};

const ROUNDS: u64 = 6;
const WRITERS: u64 = 6;

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn blokctl(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_blokctl"));
    command.arg("objects").args(args).arg("--data").arg(dir);
    command
        .env_remove("BLOK_OBJECTS_DB")
        .env_remove("BLOK_OBJECTS_ROOT_KEY");
    command
}

fn replicas(dir: &Path) -> Vec<String> {
    ["a", "b", "c"]
        .iter()
        .map(|n| format!("--replica={n}={}", dir.join(n).display()))
        .collect()
}

async fn serve(dir: &Path, port: u16) -> Server {
    let listen = format!("--listen=127.0.0.1:{port}");
    let child = blokctl(dir, &["serve", &listen])
        .args(replicas(dir))
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let server = Server(child);
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    for _ in 0..400 {
        let health = http.get(format!("http://127.0.0.1:{port}/-/health"));
        if health.send().await.is_ok_and(|r| r.status() == 200) {
            return server;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the store did not start");
}

/// The content of object `n`: from one block to several.
fn content(n: u64) -> Vec<u8> {
    let sizes = [100, 60_000, 1_100_000, 3_300_000];
    bytes(sizes[usize::try_from(n % 4).unwrap()], n)
}

/// Uploads until the server is gone. Answers what was acknowledged.
async fn upload(s3: Client, next: Arc<AtomicU64>, stop: Arc<AtomicBool>) -> Vec<u64> {
    let mut acknowledged = Vec::new();
    while !stop.load(Ordering::Relaxed) {
        let n = next.fetch_add(1, Ordering::Relaxed);
        let (path, body) = (format!("/kill/{n}"), content(n));
        let payload = blok_objects::blob::hex(&blok_objects::blob::sha256(&body));
        let (headers, _, _) = s3.sign(&Method::PUT, &path, &[], &[], &payload);
        let mut request = s3.http.put(format!("{}{path}", s3.endpoint)).body(body);
        for (name, value) in headers.iter().filter(|(n, _)| *n != "host") {
            request = request.header(name, value);
        }
        match request.send().await {
            Ok(answer) if answer.status() == 200 => acknowledged.push(n),
            Ok(answer) => panic!("{}", answer.status()),
            Err(_) => break,
        }
    }
    acknowledged
}

#[tokio::test(flavor = "multi_thread")]
async fn a_killed_store_keeps_what_it_acknowledged() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let key = blokctl(dir, &["keys", "add", "--json"]).output().unwrap();
    let key: serde_json::Value = serde_json::from_slice(&key.stdout).unwrap();
    let text = |name: &str| key[name].as_str().unwrap().to_owned();
    let s3 = Client::new(
        &format!("http://127.0.0.1:{port}"),
        &text("accessKeyId"),
        &text("secretAccessKey"),
    );
    assert!(
        blokctl(dir, &["buckets", "add", "kill"])
            .status()
            .unwrap()
            .success()
    );

    let next = Arc::new(AtomicU64::new(0));
    let mut acknowledged = BTreeSet::new();
    for round in 0..ROUNDS {
        let mut server = serve(dir, port).await;
        let stop = Arc::new(AtomicBool::new(false));
        let writers: Vec<_> = (0..WRITERS)
            .map(|_| tokio::spawn(upload(s3.clone(), Arc::clone(&next), Arc::clone(&stop))))
            .collect();
        tokio::time::sleep(Duration::from_millis(250 + round * 137)).await;
        // SIGKILL, with uploads at every stage.
        server.0.kill().unwrap();
        stop.store(true, Ordering::Relaxed);
        for writer in writers {
            acknowledged.extend(writer.await.unwrap());
        }
    }
    assert!(
        acknowledged.len() > 20,
        "{} uploads in all",
        acknowledged.len()
    );

    let server = serve(dir, port).await;
    let mut listed = BTreeSet::new();
    let mut after = String::new();
    loop {
        let page = s3.list("kill", &[("start-after", &after)]).await.all("Key");
        let Some(last) = page.last() else { break };
        after.clone_from(last);
        listed.extend(page.iter().map(|k| k.parse::<u64>().unwrap()));
    }
    let lost: Vec<_> = acknowledged.difference(&listed).collect();
    assert!(lost.is_empty(), "acknowledged and gone: {lost:?}");
    for n in &listed {
        let got = s3.get(&format!("/kill/{n}")).await.ok();
        assert!(got.body == content(*n), "object {n} is not what was sent");
    }

    // A backup is taken beside the running store; what writes to its folders is refused.
    let out = format!("--out={}", dir.join("backup").display());
    let run = |args: &[&str]| blokctl(dir, args).args(replicas(dir)).output().unwrap();
    let backup = run(&["backup", &out]);
    let text = String::from_utf8_lossy(&backup.stdout).into_owned();
    let expected = format!("1 buckets and {} objects", listed.len());
    assert!(
        backup.status.success() && text.starts_with(&expected),
        "{text}"
    );
    let scrub = run(&["scrub"]);
    let text = String::from_utf8_lossy(&scrub.stderr).into_owned();
    assert!(!scrub.status.success() && text.contains("in use"), "{text}");
    drop(server);

    // Offline, every copy is read: a third copy the kill cut short is made again.
    for expected in ["repaired", " 0 broken"] {
        let scrub = blokctl(dir, &["scrub"])
            .args(replicas(dir))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&scrub.stdout).into_owned();
        assert!(scrub.status.success() && text.contains(expected), "{text}");
    }
}
