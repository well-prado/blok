//! `blokctl serve` as a real process keeps its port open for a while after `SIGTERM` (BLOK-464),
//! so a request that a load balancer sends to a replica it is removing is still answered.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use blok_cli::{Cli, execute_cli};
use blok_domain::HostOs;
use blok_engine::FakeBinaryProbe;
use clap::Parser;

struct Served {
    child: Child,
    port: u16,
    dir: PathBuf,
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The status of `path` on a connection of its own, or 0 when the port is closed.
fn status(port: u16, path: &str) -> u16 {
    let ask = || -> std::io::Result<String> {
        let mut tcp = TcpStream::connect(("127.0.0.1", port))?;
        tcp.set_read_timeout(Some(Duration::from_secs(5)))?;
        write!(
            tcp,
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        )?;
        let mut text = String::new();
        tcp.read_to_string(&mut text)?;
        Ok(text)
    };
    ask()
        .ok()
        .and_then(|text| text.split(' ').nth(1)?.parse().ok())
        .unwrap_or(0)
}

async fn serve(name: &str, mode: &str, delay: &str) -> Served {
    let dir = std::env::temp_dir().join(format!("blok-cli-stop-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("bun", "1.4.5");
    let cli = Cli::parse_from(["blokctl", "init", ".", "--runtimes", "runtime.bun"]);
    execute_cli(cli, &dir, &probe).await.unwrap();
    let (child, port) = start(&dir, mode, delay);
    let mut served = Served { child, port, dir };
    let deadline = Instant::now() + Duration::from_mins(1);
    while status(served.port, "/ready") != 200 {
        assert!(Instant::now() < deadline, "{mode} did not start");
        // Another process may have taken the port between the look and the start.
        if served.child.try_wait().unwrap().is_some() {
            (served.child, served.port) = start(&served.dir, mode, delay);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    served
}

fn start(dir: &Path, mode: &str, delay: &str) -> (Child, u16) {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let child = Command::new(env!("CARGO_BIN_EXE_blokctl"))
        .arg("--cwd")
        .arg(dir)
        .args([mode, "--host", "127.0.0.1", "--memory"])
        .args(["--port", &port.to_string()])
        .env("BLOK_JWT_SECRET", "stop-test-secret-0123456789abcdef")
        .env("BLOK_STOP_DELAY_SECONDS", delay)
        .env_remove("DATABASE_URL")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    (child, port)
}

fn signal(served: &Served, name: &str) {
    let pid = served.child.id().to_string();
    let sent = Command::new("kill").args([name, &pid]).status().unwrap();
    assert!(sent.success());
}

/// Waits for a clean exit and says how long after `since` it came.
async fn exited(served: &mut Served, since: Instant) -> Duration {
    loop {
        if let Some(status) = served.child.try_wait().unwrap() {
            assert!(status.success(), "{status}");
            return since.elapsed();
        }
        assert!(since.elapsed() < Duration::from_secs(30), "still running");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn new_requests_are_answered_for_a_while_after_sigterm() {
    let mut served = serve("term", "serve", "4").await;
    signal(&served, "-TERM");
    let sent = Instant::now();
    while sent.elapsed() < Duration::from_secs(3) {
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(status(served.port, "/health"), 200);
        assert_eq!(status(served.port, "/ready"), 503);
    }
    assert!(exited(&mut served, sent).await >= Duration::from_secs(4));
    assert_eq!(status(served.port, "/health"), 0);
}

#[tokio::test]
async fn ctrl_c_does_not_wait() {
    let mut served = serve("int", "serve", "20").await;
    signal(&served, "-INT");
    assert!(exited(&mut served, Instant::now()).await < Duration::from_secs(10));
}

/// No balancer sends requests to `dev`, which restarts often: it stops at once, in a container of
/// Kubernetes or Azure too (BLOK-492).
#[tokio::test]
async fn dev_does_not_wait() {
    let mut served = serve("dev", "dev", "20").await;
    signal(&served, "-TERM");
    assert!(exited(&mut served, Instant::now()).await < Duration::from_secs(10));
}

/// A port somebody else has ends the server with its error, whatever it had started meanwhile
/// (BLOK-758).
#[tokio::test]
async fn a_taken_port_ends_serve_at_once() {
    let served = serve("taken", "serve", "0").await;
    let db = format!(
        "sqlite://{}?mode=rwc",
        served.dir.join("b.sqlite").display()
    );
    for more in [&[][..], &["--workers"][..]] {
        let log = served.dir.join("second.log");
        let mut second = Command::new(env!("CARGO_BIN_EXE_blokctl"))
            .arg("--cwd")
            .arg(&served.dir)
            .args(["serve", "--host", "127.0.0.1", "--db", &db])
            .args(["--port", &served.port.to_string()])
            .args(more)
            .env("BLOK_JWT_SECRET", "stop-test-secret-0123456789abcdef")
            // What a platform that puts apps to sleep sets; nobody answers there.
            .env("BLOK_WAKE_URL", "http://127.0.0.1:9/wake")
            .env("BLOK_WAKE_TOKEN", "stop-test-wake")
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        let since = Instant::now();
        let ended = loop {
            if let Some(status) = second.try_wait().unwrap() {
                break Some(status);
            }
            if since.elapsed() > Duration::from_secs(15) {
                let _ = second.kill();
                let _ = second.wait();
                break None;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let said = std::fs::read_to_string(&log).unwrap();
        assert!(ended.is_some_and(|s| !s.success()), "{more:?}: {said}");
        assert!(said.contains("error [server_bind_failed]"), "{said}");
    }
    assert_eq!(status(served.port, "/health"), 200);
}
