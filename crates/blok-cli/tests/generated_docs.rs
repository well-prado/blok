//! The generated reference in `docs/reference/` (Plane BLOK-23) matches the code: the CLI, the
//! v1 schemas and blok.json. Regenerate with `blokctl reference --out docs/reference` (or run this
//! test with `BLOK_UPDATE_REFERENCE=1`).

use std::path::PathBuf;

use blok_cli::reference::{cmd_reference, generated_files, stale_files};

fn docs_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs")
}

#[test]
fn the_committed_reference_is_up_to_date() {
    let dir = docs_dir();
    if std::env::var_os("BLOK_UPDATE_REFERENCE").is_some() {
        cmd_reference(&dir, false).unwrap();
    }
    if let Err(err) = cmd_reference(&dir, true) {
        panic!(
            "{}\nRegenerate: BLOK_UPDATE_REFERENCE=1 cargo test -p blok-cli --test generated_docs",
            err.message
        );
    }
}

#[test]
fn a_stale_reference_is_caught() {
    let files = generated_files(&docs_dir()).unwrap();
    let dir = std::env::temp_dir().join(format!("blok-reference-{}", std::process::id()));
    for (rel, text) in &files {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    assert!(stale_files(&dir, &files).is_empty());
    std::fs::write(dir.join("reference/cli.md"), "# old\n").unwrap();
    std::fs::remove_file(dir.join("site/templates/content/nav.json")).unwrap();
    assert_eq!(
        stale_files(&dir, &files),
        vec!["reference/cli.md", "site/templates/content/nav.json"]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_cli_reference_covers_every_visible_command() {
    let files = generated_files(&docs_dir()).unwrap();
    let cli = &files
        .iter()
        .find(|(p, _)| p == "reference/cli.md")
        .unwrap()
        .1;
    for command in [
        "## blokctl check",
        "## blokctl new node",
        "## blokctl cloud deploy",
        "## blokctl migrate up",
    ] {
        assert!(cli.contains(command), "missing {command}");
    }
    assert!(
        !cli.contains("## blokctl reference"),
        "the hidden command stays out"
    );
}

#[test]
fn every_contract_in_the_repo_uses_only_v1_contract_fields() {
    let schema = blok_cli::schemas::contract_schema();
    let known: Vec<&String> = schema["properties"].as_object().unwrap().keys().collect();
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut stack = vec![root.join("crates"), root.join("docs")];
    let mut seen = 0;
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                if !path.ends_with("target") && !path.ends_with("node_modules") {
                    stack.push(path);
                }
                continue;
            }
            if !path.to_string_lossy().ends_with(".contract.json") {
                continue;
            }
            let doc: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            for key in doc.as_object().unwrap().keys() {
                assert!(
                    known.contains(&key),
                    "{}: \"{key}\" is not in the v1 contract schema",
                    path.display()
                );
            }
            seen += 1;
        }
    }
    assert!(seen > 10, "found only {seen} contracts");
}
