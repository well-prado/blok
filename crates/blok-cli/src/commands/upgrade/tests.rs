use std::path::Path;

use super::*;
use crate::commands::deploy::cmd_deploy_init;
use crate::commands::managed::test_dir;
use crate::commands::marketplace::cmd_add_block;
use blok_registry::compute_digest;

fn project(tag: &str) -> PathBuf {
    let dir = test_dir(tag);
    std::fs::write(
        dir.join("blok.json"),
        r#"{ "name": "shop", "version": "0.1.0", "blok": "3.0.0-beta.4" }"#,
    )
    .unwrap();
    dir
}

fn read(dir: &Path, rel: &str) -> String {
    std::fs::read_to_string(dir.join(rel)).unwrap_or_default()
}

fn opts(check: bool) -> UpgradeOptions {
    UpgradeOptions {
        check,
        no_self: true,
        skip_connectors: true,
        ..UpgradeOptions::default()
    }
}

/// Makes `rel` of an ejected block look as an older release ejected it.
fn age_block_file(dir: &Path, slug: &str, rel: &str) {
    let old = format!("{}\n// older release\n", read(dir, rel));
    std::fs::write(dir.join(rel), &old).unwrap();
    std::fs::write(dir.join(".blok/blocks-base").join(slug).join(rel), &old).unwrap();
    let path = dir.join(format!("blocks/{slug}.block.json"));
    let mut manifest = BlockInstallManifest::load(&path).unwrap();
    manifest
        .files
        .insert(rel.to_owned(), compute_digest(old.as_bytes()));
    manifest.save(&path).unwrap();
}

fn age_generated_file(dir: &Path, rel: &str, from: &str, to: &str) {
    for path in [dir.join(rel), dir.join(".blok/managed-base").join(rel)] {
        let text = std::fs::read_to_string(&path).unwrap().replace(from, to);
        std::fs::write(&path, text).unwrap();
    }
}

fn stale_project(tag: &str) -> PathBuf {
    let dir = project(tag);
    cmd_add_block(&dir, "@blok/queue", "sql", false).unwrap();
    let manifest = BlockInstallManifest::load(&dir.join("blocks/queue.block.json")).unwrap();
    let rel = manifest.files.keys().next().unwrap().clone();
    age_block_file(&dir, "queue", &rel);
    cmd_deploy_init(&dir, "fly", None, None, None, false).unwrap();
    let tag_now = format!("blokctl:{CURRENT}");
    age_generated_file(&dir, "Dockerfile", &tag_now, "blokctl:3.0.0-beta.4");
    std::fs::write(dir.join("AGENTS.md"), "# my own guide\n").unwrap();
    std::fs::create_dir_all(dir.join("client")).unwrap();
    std::fs::write(
        dir.join("client/package.json"),
        "{\n  \"devDependencies\": {\n    \"@blokjs/inertia-client\": \"^2.0.0\",\n    \"vite\": \"^8.0.0\"\n  }\n}\n",
    )
    .unwrap();
    dir
}

#[tokio::test]
async fn a_check_reports_every_step_and_writes_nothing() {
    let dir = stale_project("upgrade-check");
    let before = read(&dir, "Dockerfile");
    let out = upgrade_project(&dir, &opts(true)).await.unwrap();
    assert!(out.contains("from BLOK 3.0.0-beta.4 to"), "{out}");
    assert!(out.contains("Read before deploying"), "{out}");
    assert!(out.contains("@blok/queue: "), "{out}");
    assert!(out.contains("Dockerfile: updated"), "{out}");
    assert!(out.contains("AGENTS.md: edited by you"), "{out}");
    assert!(out.contains("@blokjs/inertia-client ^2.0.0 -> "), "{out}");
    assert!(out.contains("Nothing was written"), "{out}");
    assert_eq!(read(&dir, "Dockerfile"), before);
    assert!(read(&dir, "blok.json").contains("3.0.0-beta.4"));
    assert!(!dir.join(".blok/upgrade").exists());
}

#[tokio::test]
async fn an_upgrade_brings_the_project_to_this_release() {
    let dir = stale_project("upgrade-apply");
    let out = upgrade_project(&dir, &opts(false)).await.unwrap();
    assert!(out.contains("Upgraded @blok/queue"), "{out}");
    assert!(read(&dir, "Dockerfile").contains(&format!("blokctl:{CURRENT}")));
    assert_eq!(read(&dir, "AGENTS.md"), "# my own guide\n");
    assert!(read(&dir, ".blok/upgrade/AGENTS.md").contains("Blok 3 Project Guide"));
    assert!(!read(&dir, "client/package.json").contains("^2.0.0"));
    assert!(read(&dir, "client/package.json").contains("\"vite\": \"^8.0.0\""));
    let config = BlokProjectConfig::load(&dir).unwrap();
    assert_eq!(config.blok.as_deref(), Some(CURRENT));
    assert!(out.contains("1 file(s) need you"), "{out}");

    let again = upgrade_project(&dir, &opts(false)).await.unwrap();
    assert!(
        again.contains("@blok/queue") && again.contains("up to date"),
        "{again}"
    );
    assert!(again.contains("Dockerfile: up to date"), "{again}");
    assert!(!again.contains("Read before deploying"), "{again}");
}

#[tokio::test]
async fn a_project_ahead_of_this_blokctl_is_refused() {
    let dir = project("upgrade-ahead");
    let ahead = UpgradeOptions {
        from: Some("99.0.0".to_owned()),
        ..opts(false)
    };
    let err = upgrade_project(&dir, &ahead).await.unwrap_err();
    assert_eq!(err.code, "project_newer_than_blokctl");
}

#[test]
fn a_package_version_is_set_in_place() {
    let text = "{\n  \"a\": \"1\",\n  \"@blokjs/x\" :  \"^1.0.0\", \"b\": \"2\"\n}";
    let next = set_string_value(text, "@blokjs/x", "^2.0.0").unwrap();
    assert_eq!(
        next,
        "{\n  \"a\": \"1\",\n  \"@blokjs/x\" :  \"^2.0.0\", \"b\": \"2\"\n}"
    );
    assert!(set_string_value(text, "@blokjs/y", "1").is_none());
}

/// BLOK-208: a block node that keeps its version but gains an error breaks the app's own
/// workflow that calls it; the upgrade names both and exits non-zero.
#[tokio::test]
async fn a_block_node_that_gains_an_error_fails_the_upgrade_and_names_the_caller() {
    let dir = project("upgrade-grown-errors");
    cmd_add_block(&dir, "@blok/queue", "sql", false).unwrap();
    let rel = "nodes/v1/queue/enqueue/enqueue.contract.json";
    // As an older release ejected it: the same id, without its error.
    let mut contract: Value = serde_json::from_str(&read(&dir, rel)).unwrap();
    contract["errors"] = serde_json::json!([]);
    let older = serde_json::to_string_pretty(&contract).unwrap();
    std::fs::write(dir.join(rel), &older).unwrap();
    std::fs::write(dir.join(".blok/blocks-base/queue").join(rel), &older).unwrap();
    let path = dir.join("blocks/queue.block.json");
    let mut manifest = BlockInstallManifest::load(&path).unwrap();
    manifest
        .files
        .insert(rel.to_owned(), compute_digest(older.as_bytes()));
    manifest.save(&path).unwrap();
    let mine = "workflows/v1/jobs/push/push.json";
    std::fs::create_dir_all(dir.join("workflows/v1/jobs/push")).unwrap();
    std::fs::write(
        dir.join(mine),
        r#"{ "name": "Push", "version": "1.0.0",
  "trigger": { "http": { "method": "POST", "path": "/push" } },
  "steps": [{ "name": "job", "node": "queue/enqueue-job@1",
    "inputs": { "queue": "mail", "payload": { "to": "a@b.c" } } }] }"#,
    )
    .unwrap();
    assert!(
        cmd_check_with(&dir, None).await.is_ok(),
        "the app passes before"
    );

    let err = upgrade_project(&dir, &opts(false)).await.unwrap_err();
    assert_eq!(err.code, "upgrade_broke_check", "{}", err.message);
    assert!(
        err.message
            .contains("BREAKING queue/enqueue-job@1 can now fail with invalid_input"),
        "{}",
        err.message
    );
    assert!(
        err.message.contains(&format!("called by your {mine}")),
        "{}",
        err.message
    );
}
