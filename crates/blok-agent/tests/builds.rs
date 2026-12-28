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

/// Answers every request with 404 and keeps its `Authorization`, over TLS with a certificate of `ca`.
async fn tls_git(seen: Arc<std::sync::Mutex<Vec<String>>>) -> (String, String) {
    use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let ca_key = KeyPair::generate().unwrap();
    let mut ca = CertificateParams::new(Vec::new()).unwrap();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_pem = ca.self_signed(&ca_key).unwrap().pem();
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec!["127.0.0.1".into()])
        .unwrap()
        .signed_by(&key, &Issuer::new(ca, ca_key))
        .unwrap();
    let config = rustls::ServerConfig::builder_with_provider(blok_agent::peer::provider())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}/acme/shop.git", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let Ok(mut tls) = acceptor.accept(tcp).await else {
                continue;
            };
            let mut head = vec![0; 8192];
            let n = tls.read(&mut head).await.unwrap_or(0);
            let head = String::from_utf8_lossy(&head[..n]).to_lowercase();
            // git may end the handshake before it looks at the certificate, and then says nothing.
            if let Some(auth) = head.lines().find(|l| l.starts_with("authorization:")) {
                seen.lock().unwrap().push(auth.to_owned());
            }
            let _ = tls
                .write_all(
                    b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                )
                .await;
            let _ = tls.shutdown().await;
        }
    });
    (url, ca_pem)
}

/// A Git server whose certificate an internal authority made is trusted with that authority's own
/// certificate, and gets no access without it (CLOUD-631).
#[tokio::test]
async fn a_server_of_an_internal_authority_needs_its_certificate() {
    let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let (url, ca) = tls_git(Arc::clone(&seen)).await;
    for git_ca in [None, Some(ca)] {
        let trusted = git_ca.is_some();
        let tmp = tempfile::tempdir().unwrap();
        let b = Arc::new(Builder::new(
            Arc::new(common::FakeRuntime::default()),
            Arc::new(common::FakeControl {
                git_ca,
                ..Default::default()
            }),
            tmp.path().join("builds"),
            "blokctl".into(),
        ));
        let mut private = spec("bld_1", &url, ".");
        private.git.auth = true;
        b.sync(&[private]);
        let error = settled(&b, "bld_1").await.error.unwrap_or_default();
        let reached = !seen.lock().unwrap().is_empty();
        assert_eq!(reached, trusted, "{error}");
        assert_eq!(error.contains("not found"), trusted, "{error}");
    }
    let seen = seen.lock().unwrap();
    assert!(seen[0].ends_with("zm9ylxrlc3rz"), "{seen:?}");
}

#[test]
fn the_access_to_a_repository_is_not_in_its_debug_text() {
    let auth = blok_agent::control::GitAuth {
        header: "Authorization: Basic Zm9yLXRlc3Rz".into(),
        ca: None,
    };
    assert!(!format!("{auth:?}").contains("Zm9y"), "{auth:?}");
}
