//! BLOK-756: `blokctl doctor` warns about an official block that lacks a security fix, also when it
//! fails for another reason, until `blokctl upgrade` brings the fix.
#![allow(clippy::unwrap_used)]

use std::path::Path;
use std::process::Command;

const LACKS: &str = "Warning: @blok/auth 2.2.0 lacks";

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

fn blokctl(dir: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_blokctl"))
        .arg("--cwd")
        .arg(dir)
        .args(args)
        .env_remove("DATABASE_URL")
        .env_remove("BLOK_JWT_SECRET")
        .output()
        .unwrap();
    let text = [out.stdout, out.stderr].map(|b| String::from_utf8_lossy(&b).into_owned());
    (out.status.success(), text.concat())
}

#[test]
fn doctor_warns_an_old_project_until_it_upgrades() {
    let old = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/old-projects/v3.0.0-beta.1/project");
    let dir = std::env::temp_dir().join(format!("blok-doctor-fixes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy_tree(&old, &dir);

    let (ok, said) = blokctl(&dir, &["doctor"]);
    assert!(ok, "a pending fix is a warning, not a failure: {said}");
    assert!(said.contains("Doctor OK") && said.contains(LACKS), "{said}");
    assert!(said.contains("fixed in 3.7.1") && said.contains("Run `blokctl upgrade`"));

    // Two other failures: one that doctor collects, and one that stops it before its report.
    let broken = dir.join("workflows/v1/broken/broken.json");
    std::fs::create_dir_all(broken.parent().unwrap()).unwrap();
    let unknown_node = r#"{
        "id": "broken", "version": 1,
        "trigger": { "http": { "method": "GET", "path": "/broken" } },
        "steps": [{ "id": "a", "use": "no/such@1" }]
    }"#;
    for text in [unknown_node, "<<<<<<< yours\n"] {
        std::fs::write(&broken, text).unwrap();
        let (ok, said) = blokctl(&dir, &["doctor"]);
        assert!(!ok && said.contains("error ["), "{said}");
        assert!(said.contains(LACKS), "{said}");
    }
    std::fs::remove_file(&broken).unwrap();

    let (ok, said) = blokctl(&dir, &["upgrade", "--no-self", "--skip-connectors"]);
    assert!(ok, "{said}");
    let (ok, said) = blokctl(&dir, &["doctor"]);
    assert!(ok && !said.contains("security fix"), "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}
