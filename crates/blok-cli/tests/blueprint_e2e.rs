//! `blokctl new <app> --blueprint <name>` and `blokctl blueprints list|show`: every official
//! blueprint makes an app that `blokctl check` passes, with its blocks, resources, page app,
//! observability and deploy files; a catalog blueprint brings its own files; a bad blueprint is
//! refused before anything is written.
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

use blok_cli::{Cli, execute_cli};
use blok_domain::{BlokError, HostOs};
use blok_engine::FakeBinaryProbe;
use clap::Parser;
use serde_json::{Value, json};

fn fresh_dir(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("blok-blueprint-e2e-{label}-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn run(dir: &Path, args: &[&str]) -> Result<String, BlokError> {
    let probe = FakeBinaryProbe::new(HostOs::MacOs)
        .with_binary("node", "22.0.0")
        .with_binary("bun", "1.4.5");
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    execute_cli(Cli::parse_from(full), dir, &probe).await
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[tokio::test]
async fn every_official_blueprint_makes_an_app_that_checks() {
    let base = fresh_dir("official");
    let list = run(&base, &["blueprints", "list"]).await.unwrap();
    for name in ["api", "saas", "internal-tool", "event-pipeline"] {
        assert!(list.contains(&format!("{name}@1.0.0")), "{list}");
        let app = format!("{name}-app");
        let out = run(&base, &["new", &app, "--blueprint", name])
            .await
            .unwrap();
        assert!(out.contains("every workflow checks"), "{name}: {out}");
        let dir = base.join(&app);
        assert!(
            !dir.join("workflows/v1/hello").exists(),
            "{name} keeps the starter"
        );
        assert!(dir.join("blocks/auth.block.json").is_file(), "{name}");
        assert!(dir.join("workflows/v1/auth/signup/signup.json").is_file());
        let lock = read_json(&dir.join("blok.lock"));
        assert_eq!(lock["blueprints"][name]["version"], "1.0.0", "{lock}");
        assert!(run(&dir, &["doctor"]).await.is_ok(), "{name}: doctor");
    }
    let saas = base.join("saas-app");
    // The blocks' own migrations (ADR 0042) come first: the resource takes the next number.
    let migrations: Vec<String> = std::fs::read_dir(saas.join("migrations"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        migrations
            .iter()
            .any(|m| m.ends_with("_create_projects.sql")),
        "{migrations:?}"
    );
    for file in [
        "queries/projects/update.sql",
        "schemas/projects.json",
        "workflows/v1/projects/delete/delete.json",
        "client/package.json",
        "observability/docker-compose.yml",
        "deploy/cloudrun/service.yaml",
        "Dockerfile",
    ] {
        assert!(saas.join(file).is_file(), "saas lacks {file}");
    }
    let mail = read_json(&saas.join("blocks/mail.block.json"));
    assert_eq!(mail["adapter"], "resend", "{mail}");
}

#[tokio::test]
async fn show_tells_what_a_blueprint_makes() {
    let out = run(&fresh_dir("show"), &["blueprints", "show", "saas"])
        .await
        .unwrap();
    assert!(out.contains("@blok/billing"), "{out}");
    assert!(out.contains("projects (name:string"), "{out}");
    assert!(out.contains("page app:      yes"), "{out}");
}

#[tokio::test]
async fn resource_routes_are_typed_and_owned_by_the_signed_in_user() {
    let base = fresh_dir("resource");
    run(&base, &["new", "notes", "--blueprint", "api"])
        .await
        .unwrap();
    let dir = base.join("notes");
    let get = read_json(&dir.join("workflows/v1/notes/get/get.json"));
    assert_eq!(get["trigger"]["http"]["auth"]["mode"], "required");
    assert_eq!(get["trigger"]["http"]["errors"]["not_found"], 404);
    assert_eq!(
        get["steps"][0]["inputs"]["params"]["owner"],
        "${auth.subject}"
    );
    let create = read_json(&dir.join("workflows/v1/notes/create/create.json"));
    assert_eq!(create["trigger"]["http"]["status"], 201);
    assert_eq!(create["steps"][0]["node"], "id/uuid@1");
    let list = read_json(&dir.join("workflows/v1/notes/list/list.json"));
    assert_eq!(list["steps"][2]["node"], "data/page@1");
    assert_eq!(list["trigger"]["http"]["errors"]["invalid_cursor"], 400);
    assert!(!dir.join("nodes/v1/ids").exists());
    let insert = std::fs::read_to_string(dir.join("queries/notes/create.sql")).unwrap();
    assert!(insert.contains("CAST(:pinned AS INTEGER)"), "{insert}");
    let table = std::fs::read_to_string(dir.join("migrations/0003_create_notes.sql")).unwrap();
    assert!(table.contains("title TEXT NOT NULL"), "{table}");
    assert!(table.contains("body TEXT,"), "{table}");
    let openapi = run(&dir, &["openapi"]).await.unwrap();
    assert!(openapi.contains("/notes/{id}"), "{openapi}");
}

/// A catalog with one blueprint, `crm`: a resource, an env name and a file of its own.
fn write_catalog(root: &Path, fields: &Value) {
    let dir = root.join("blueprints/crm");
    std::fs::create_dir_all(dir.join("files/templates")).unwrap();
    std::fs::write(dir.join("files/templates/welcome.txt"), "Hi {{name}}\n").unwrap();
    let blueprint = json!({
        "blueprint": 1, "name": "crm", "version": "0.2.0",
        "description": "Contacts and deals.",
        "runtimes": ["runtime.nodejs"],
        "blocks": ["@blok/auth"],
        "resources": [{ "name": "contacts", "fields": fields }],
        "env": ["BLOK_PUBLIC_APP_NAME"],
        "setup": ["Import your contacts."]
    });
    std::fs::write(dir.join("blueprint.json"), blueprint.to_string()).unwrap();
    let index = json!({ "blueprints": [{
        "name": "crm", "version": "0.2.0", "description": "Contacts and deals.",
        "path": "blueprints/crm"
    }] });
    std::fs::write(root.join("index.json"), index.to_string()).unwrap();
}

#[tokio::test]
async fn a_catalog_blueprint_brings_its_own_files() {
    let (base, catalog) = (fresh_dir("catalog"), fresh_dir("catalog-src"));
    write_catalog(
        &catalog,
        &json!(["name:string", "email:string", "score:integer?"]),
    );
    let from = catalog.to_str().unwrap();
    let list = run(&base, &["blueprints", "list", "--from", from])
        .await
        .unwrap();
    assert!(list.contains("crm@0.2.0"), "{list}");
    let out = run(&base, &["new", "crm", "--blueprint", "crm", "--from", from])
        .await
        .unwrap();
    assert!(out.contains("every workflow checks"), "{out}");
    assert!(out.contains("Next: Import your contacts."), "{out}");
    let dir = base.join("crm");
    assert!(dir.join("templates/welcome.txt").is_file());
    assert!(dir.join("workflows/v1/contacts/list/list.json").is_file());
    let project = read_json(&dir.join("blok.json"));
    assert_eq!(project["env"], json!(["BLOK_PUBLIC_APP_NAME"]));
    let lock = read_json(&dir.join("blok.lock"));
    assert_eq!(lock["blueprints"]["crm"]["source"], from);
}

#[tokio::test]
async fn a_bad_blueprint_is_refused() {
    let (base, catalog) = (fresh_dir("bad"), fresh_dir("bad-src"));
    write_catalog(&catalog, &json!(["id:string"]));
    let from = catalog.to_str().unwrap();
    let err = run(&base, &["new", "crm", "--blueprint", "crm", "--from", from])
        .await
        .unwrap_err();
    assert!(err.message.contains("id:string"), "{}", err.message);
    let err = run(&base, &["new", "x", "--blueprint", "nope", "--from", from])
        .await
        .unwrap_err();
    assert_eq!(err.code, "blueprint_not_found", "{}", err.message);
    let err = run(&base, &["new", "x"]).await.unwrap_err();
    assert!(err.message.contains("blueprint"), "{}", err.message);
}

#[tokio::test]
async fn new_node_and_workflow_still_work() {
    let base = fresh_dir("subcommands");
    run(&base, &["init", "."]).await.unwrap();
    let out = run(
        &base,
        &["new", "node", "shop/price@1", "--runtime", "runtime.nodejs"],
    )
    .await
    .unwrap();
    assert!(out.contains("shop/price@1"), "{out}");
}
