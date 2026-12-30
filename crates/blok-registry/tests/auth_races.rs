//! BLOK-753: a session that ends (sign out everywhere, a proved e-mail, a new password) while the
//! `@blok/auth` handlers renew or open it. `auth_races/driver.mjs` runs the real handlers on one
//! connection and what ends the session on another, at every point between their queries. On SQLite,
//! and on Postgres when `BLOK_TEST_POSTGRES_URL` is set (a login that may CREATE DATABASE).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use blok_registry::{block_features, find_builtin_block, with_features};
use serde_json::Value;

const DRIVER: &str = include_str!("auth_races/driver.mjs");
const DB: &str = include_str!("auth_races/db.mjs");
/// The driver takes a few seconds; one that waits for a lock nobody frees is stopped here.
const DEADLINE: Duration = Duration::from_secs(120);

/// The driver's process, stopped when the test ends in any way.
struct Driver(Child);

impl Driver {
    /// How it ended, or `None` when it was still running at the deadline.
    fn wait(&mut self) -> Option<ExitStatus> {
        let started = Instant::now();
        while started.elapsed() < DEADLINE {
            if let Some(status) = self.0.try_wait().unwrap() {
                return Some(status);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `node:sqlite` needs Node.js 22.
fn has_node() -> bool {
    let Ok(out) = Command::new("node").arg("--version").output() else {
        return false;
    };
    let version = String::from_utf8_lossy(&out.stdout);
    let major = version.trim().trim_start_matches('v').split('.').next();
    major
        .and_then(|m| m.parse::<u32>().ok())
        .is_some_and(|m| m >= 22)
}

/// A folder of this run alone, in the one Cargo keeps under `target` for integration tests.
fn new_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!("auth-races-{label}-{}-{nanos}", std::process::id());
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    // `create_dir` refuses a folder that is there, so no earlier run is written over.
    std::fs::create_dir(&dir).unwrap();
    dir
}

/// The block's `sql` tree, as `add block` ejects it (migrations unnumbered), with the driver.
fn eject(label: &str) -> PathBuf {
    let dir = new_dir(label);
    let all: Vec<String> = block_features("auth")
        .iter()
        .filter(|f| f.name != "tenants")
        .map(|f| f.name.to_owned())
        .collect();
    let auth = with_features(&find_builtin_block("@blok/auth").unwrap(), "sql", &all).unwrap();
    for file in auth.files_for("sql") {
        write(&dir.join(&file.relative_path), &file.content);
    }
    write(&dir.join("driver.mjs"), DRIVER);
    write(&dir.join("db.mjs"), DB);
    dir
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn race(kind: &str, url: &str) {
    if !has_node() {
        eprintln!("skipped: Node.js 22+ (node:sqlite) is not on PATH");
        return;
    }
    let dir = eject(kind);
    let (out, err) = (dir.join("report.json"), dir.join("stderr.txt"));
    let mut driver = Driver(
        Command::new("node")
            .arg("--no-warnings")
            .arg(dir.join("driver.mjs"))
            .args([dir.as_os_str(), kind.as_ref(), url.as_ref()])
            .stdout(File::create(&out).unwrap())
            .stderr(File::create(&err).unwrap())
            .spawn()
            .unwrap(),
    );
    let status = driver.wait();
    let report = std::fs::read_to_string(&out).unwrap();
    let errors = std::fs::read_to_string(&err).unwrap();
    assert!(
        status.is_some_and(|s| s.success()),
        "{kind}: {status:?} (None: stopped after {DEADLINE:?})\n{report}\n{errors}"
    );
    let report: Value = serde_json::from_str(report.trim()).unwrap();
    assert_eq!(report["failures"], serde_json::json!([]), "{kind}");
    assert!(report["cases"].as_u64().unwrap() > 150, "{kind}: {report}");
}

#[test]
fn what_ends_a_session_ends_the_one_being_renewed_on_sqlite() {
    race("sqlite", "");
}

#[test]
fn what_ends_a_session_ends_the_one_being_renewed_on_postgres() {
    let Ok(url) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        eprintln!("skipped: BLOK_TEST_POSTGRES_URL is not set");
        return;
    };
    race("postgres", &url);
}
