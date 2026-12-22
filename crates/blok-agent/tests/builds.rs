//! Builds: clone a git ref, build with the runtime, report the digest; a path that leaves the
//! checkout fails the build.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use blok_agent::builds::Builder;
use blok_cloud_core::types::{BuildSpec, BuildState, BuildStatus, GitSource};

fn git(dir: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .args([
            "-c",
            "user.email=t@example.com",
            "-c",
            "user.name=t",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(dir)
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

fn spec(id: &str, url: &str, path: &str) -> BuildSpec {
    BuildSpec {
        id: id.into(),
        app: "app_shop".into(),
        release: "rel_1".into(),
        git: GitSource {
            url: url.into(),
            git_ref: "main".into(),
            path: path.into(),
            auth: false,
        },
        image: "apps/shop:rel_1".into(),
    }
}

async fn settled(b: &Builder, id: &str) -> BuildStatus {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let s = b.statuses().into_iter().find(|s| s.id == id).unwrap();
        if matches!(s.state, BuildState::Succeeded | BuildState::Failed) {
            return s;
        }
        assert!(Instant::now() < deadline, "build {id} still {:?}", s.state);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn builds_a_git_ref_and_reports_the_digest() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "--quiet"]);
    std::fs::write(repo.join("Dockerfile"), "FROM scratch\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "one"]);
    let runtime = Arc::new(common::FakeRuntime::default());
    let b = Arc::new(Builder::new(
        runtime,
        Arc::new(common::FakeControl::default()),
        tmp.path().join("builds"),
        "blokctl".into(),
    ));
    let url = repo.to_string_lossy().into_owned();
    b.sync(&[spec("bld_1", &url, "."), spec("bld_2", &url, "../etc")]);
    let ok = settled(&b, "bld_1").await;
    assert_eq!(ok.state, BuildState::Succeeded, "{:?}", ok.error);
    assert_eq!(ok.digest, Some(format!("sha256:{}", "a".repeat(64))));
    let bad = settled(&b, "bld_2").await;
    assert_eq!(bad.state, BuildState::Failed);
    assert!(
        bad.error
            .unwrap_or_default()
            .contains("leaves the checkout")
    );
    assert!(!tmp.path().join("builds/bld_1").exists(), "scratch removed");
    // A build the config no longer lists is forgotten.
    b.sync(&[spec("bld_1", &url, ".")]);
    assert_eq!(b.statuses().len(), 1);
}

/// A private repository is asked for with the control plane's header, which shows up nowhere else.
#[tokio::test]
async fn a_private_repository_is_fetched_with_the_header() {
    let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let log = Arc::clone(&seen);
    let app = axum::Router::new().fallback(move |headers: axum::http::HeaderMap| {
        let auth = headers.get("authorization").and_then(|v| v.to_str().ok());
        log.lock().unwrap().push(auth.unwrap_or("none").to_owned());
        async { axum::http::StatusCode::NOT_FOUND }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/acme/shop.git", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let tmp = tempfile::tempdir().unwrap();
    let b = Arc::new(Builder::new(
        Arc::new(common::FakeRuntime::default()),
        Arc::new(common::FakeControl::default()),
        tmp.path().join("builds"),
        "blokctl".into(),
    ));
    let mut private = spec("bld_1", &url, ".");
    private.git.auth = true;
    b.sync(&[private]);
    let status = settled(&b, "bld_1").await;
    let error = status.error.unwrap();
    assert!(error.contains("git fetch"), "{error}");
    assert!(!error.contains("Zm9yLXRlc3Rz"), "{error}");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.first().map(String::as_str), Some("Basic Zm9yLXRlc3Rz"));
}
