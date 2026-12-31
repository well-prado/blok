//! Projects made by older releases still run on this `blokctl` (BLOK-19).
//!
//! Each folder in `tests/fixtures/old-projects/<tag>/` holds a project an older blokctl made
//! (`project/`, its git-tracked files) and `fixture.json` (how it was made, and the routes to
//! call). This test copies each one and, with the blokctl built from this tree, runs
//! `check`, `test`, `upgrade --check` and a `serve` that answers the routes; then `upgrade`,
//! and the same again on the upgraded project. Add one per release with
//! `scripts/old-project-fixture.sh` (ADR 0033, "Old projects in CI").
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
struct Fixture {
    probes: Vec<Probe>,
}

/// One request to the served app and what it must answer.
#[derive(Deserialize)]
struct Probe {
    method: String,
    path: String,
    body: Option<Value>,
    status: u16,
    contains: Option<String>,
}

fn fixtures() -> Vec<(String, Fixture, PathBuf)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/old-projects");
    let mut all: Vec<_> = std::fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|dir| dir.join("fixture.json").is_file())
        .map(|dir| {
            let text = std::fs::read_to_string(dir.join("fixture.json")).unwrap();
            let fixture: Fixture = serde_json::from_str(&text)
                .unwrap_or_else(|e| panic!("{}/fixture.json: {e}", dir.display()));
            let tag = dir.file_name().unwrap().to_string_lossy().into_owned();
            (tag, fixture, dir.join("project"))
        })
        .collect();
    all.sort_by(|a, b| a.0.cmp(&b.0));
    all
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// `blokctl <args>` in `dir`: its output, or why it failed.
fn blokctl(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new(env!("CARGO_BIN_EXE_blokctl"))
        .arg("--cwd")
        .arg(dir)
        .args(args)
        .env_remove("DATABASE_URL")
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if out.status.success() {
        Ok(text)
    } else {
        Err(format!("`blokctl {}` failed:\n{text}", args.join(" ")))
    }
}

struct Served {
    child: Child,
    log: PathBuf,
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn serve(dir: &Path, port: u16) -> Served {
    let log = dir.join("serve.log");
    let dsn = format!("sqlite://{}?mode=rwc", dir.join("app.sqlite").display());
    let child = Command::new(env!("CARGO_BIN_EXE_blokctl"))
        .arg("--cwd")
        .arg(dir)
        .args(["serve", "--host", "127.0.0.1", "--port", &port.to_string()])
        .args(["--db", &dsn])
        .env("BLOK_JWT_SECRET", "old-projects-secret-0123456789abcdef")
        .env_remove("DATABASE_URL")
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&log).unwrap())
        .spawn()
        .unwrap();
    Served { child, log }
}

/// Boots `serve` on the project and calls every probe.
async fn serve_answers(dir: &Path, probes: &[Probe]) -> Result<(), String> {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let served = serve(dir, port);
    let base = format!("http://127.0.0.1:{port}");
    let client = reqwest::Client::new();
    let log = || std::fs::read_to_string(&served.log).unwrap_or_default();
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let ready = client.get(format!("{base}/ready")).send().await;
        if ready.is_ok_and(|r| r.status().is_success()) {
            break;
        }
        if Instant::now() > deadline {
            return Err(format!("`blokctl serve` never became ready:\n{}", log()));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    for probe in probes {
        let method = probe.method.parse().unwrap();
        let mut request = client.request(method, format!("{base}{}", probe.path));
        if let Some(body) = &probe.body {
            request = request.json(body);
        }
        let response = request.send().await.map_err(|e| e.to_string())?;
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        let wanted = probe.contains.as_deref().is_none_or(|w| text.contains(w));
        if status != probe.status || !wanted {
            return Err(format!(
                "{} {} answered {status} {text} (wanted {} {:?}); serve log:\n{}",
                probe.method,
                probe.path,
                probe.status,
                probe.contains,
                log()
            ));
        }
    }
    Ok(())
}

/// What this blokctl does with the project as the old release left it.
async fn runs_as_it_is(dir: &Path, probes: &[Probe]) -> Result<(), String> {
    blokctl(dir, &["check"])?;
    blokctl(dir, &["test"])?;
    let before = std::fs::read(dir.join("blok.json")).unwrap();
    blokctl(
        dir,
        &["upgrade", "--check", "--no-self", "--skip-connectors"],
    )?;
    if std::fs::read(dir.join("blok.json")).unwrap() != before {
        return Err("`blokctl upgrade --check` changed blok.json".into());
    }
    serve_answers(dir, probes).await
}

/// `blokctl upgrade` moves it to this release with no conflict, and it still runs.
async fn upgrades_cleanly(dir: &Path, probes: &[Probe]) -> Result<(), String> {
    let out = blokctl(dir, &["upgrade", "--no-self", "--skip-connectors"])?;
    // A release note (`    - [Upgrade] ..`) may quote the word: only what the upgrade itself says counts.
    let conflict = |line: &str| line.contains("CONFLICT") && !line.starts_with("    - [");
    if out.lines().any(conflict) {
        return Err(format!("`blokctl upgrade` left conflicts:\n{out}"));
    }
    let config: Value =
        serde_json::from_slice(&std::fs::read(dir.join("blok.json")).unwrap()).unwrap();
    if config["blok"] != env!("CARGO_PKG_VERSION") {
        return Err(format!("blok.json after `upgrade`: {config}"));
    }
    blokctl(dir, &["check"]).map_err(|e| format!("after `blokctl upgrade`: {e}"))?;
    blokctl(dir, &["test"]).map_err(|e| format!("after `blokctl upgrade`: {e}"))?;
    serve_answers(dir, probes)
        .await
        .map_err(|e| format!("after `blokctl upgrade`: {e}"))
}

#[tokio::test]
async fn projects_made_by_older_releases_run_and_upgrade() {
    let all = fixtures();
    assert!(!all.is_empty(), "no fixture in tests/fixtures/old-projects");
    let mut failures = Vec::new();
    for (tag, fixture, project) in &all {
        assert!(
            !fixture.probes.is_empty(),
            "{tag}: fixture.json has no probes"
        );
        let dir = std::env::temp_dir().join(format!("blok-old-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        copy_tree(project, &dir);
        let result = match runs_as_it_is(&dir, &fixture.probes).await {
            Ok(()) => upgrades_cleanly(&dir, &fixture.probes).await,
            Err(e) => Err(e),
        };
        match result {
            Ok(()) => {
                let _ = std::fs::remove_dir_all(&dir);
            }
            Err(e) => failures.push(format!("{tag} ({}): {e}", dir.display())),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
