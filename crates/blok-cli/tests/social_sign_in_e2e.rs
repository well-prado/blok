//! `@blok/auth --with social` (CLOUD-661): people sign in with stand-ins of Google, GitHub and
//! Apple in a real app under `blokctl dev`. `social_sign_in/driver.mjs` holds the cases.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::Path;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");

fn run(dir: &Path, program: &str, args: &[&str]) -> String {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{program} {args:?}: {said}");
    said
}

fn node_major() -> Option<u32> {
    let out = Command::new("node").arg("--version").output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.trim_start_matches('v').split('.').next()?.parse().ok()
}

#[test]
fn people_sign_in_with_google_github_and_apple_and_nobody_takes_another_account() {
    if node_major().is_none_or(|major| major < 22) {
        eprintln!("skipped: Node.js 22+ is not on PATH");
        return;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("blok-social-e2e-{nanos}"));
    std::fs::create_dir_all(&root).unwrap();
    run(&root, BIN, &["init", "app", "--runtimes", "runtime.nodejs"]);
    let dir = root.join("app");
    let block = [
        "add",
        "block",
        "@blok/auth",
        "--db",
        "sql",
        "--with",
        "social,totp",
    ];
    run(&dir, BIN, &block);
    let checked = run(&dir, BIN, &["check"]);
    assert!(!checked.contains("Verify:"), "{checked}");
    // As ejected the code reaches nobody, and the owner is told (BLOK-766).
    let told = "workflows/auth/deliver-code@1: no step sends the sign-in code";
    assert!(checked.contains(told), "{checked}");
    let driver = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/social_sign_in/driver.mjs");
    let args = [
        "--no-warnings",
        driver.to_str().unwrap(),
        BIN,
        dir.to_str().unwrap(),
    ];
    let said = run(&dir, "node", &args);
    assert!(said.contains("\"passed\""), "{said}");
    let checked = run(&dir, BIN, &["check"]);
    assert!(!checked.contains("Sign-in messages:"), "{checked}");
}
