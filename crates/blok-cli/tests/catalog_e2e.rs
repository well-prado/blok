//! `blokctl catalog search` and `blokctl add|upgrade|remove connector` against a catalog folder:
//! the connector's nodes are ejected as app code, pinned in `blok.lock`, its packages land in
//! `package.json`, an upgrade keeps the app's edits, and a removal keeps what the app changed.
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
    let dir = std::env::temp_dir().join(format!("blok-catalog-e2e-{label}-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn run(dir: &Path, args: &[&str]) -> Result<String, BlokError> {
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("bun", "1.4.5");
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    execute_cli(Cli::parse_from(full), dir, &probe).await
}

const HANDLER: &str = "// pinger/ping@1\nexport default async function execute(input, ctx) {\n  return { pong: input.text };\n}\n";

fn contract() -> Value {
    json!({
        "id": "pinger/ping@1",
        "description": "Pings the pinger service. Answers pong.",
        "input": { "type": "object", "required": ["text"], "properties": { "text": { "type": "string" } } },
        "output": { "type": "object", "additionalProperties": false, "required": ["pong"],
            "properties": { "pong": { "type": "string" } } },
        "errors": ["pinger_refused"],
        "effects": ["network"],
        "connections": { "pinger": { "provider": "pinger" } }
    })
}

/// A catalog with one connector, `pinger`, at `version` with `handler`.
fn write_catalog(root: &Path, version: &str, handler: &str) {
    let dir = root.join("connectors/dev/pinger");
    let node = dir.join("nodes/v1/pinger/ping");
    std::fs::create_dir_all(&node).unwrap();
    std::fs::write(node.join("ping.contract.json"), contract().to_string()).unwrap();
    std::fs::write(node.join("ping.ts"), handler).unwrap();
    std::fs::write(dir.join("README.md"), "# pinger\n").unwrap();
    let index = json!({ "connectors": [{
        "name": "pinger", "category": "dev", "version": version,
        "description": "Ping a service and read its pong.",
        "keywords": ["ping", "health", "uptime"],
        "path": "connectors/dev/pinger",
        "connections": { "pinger": { "provider": "pinger", "fields": {
            "token": "The API token (secret).", "apiBase": "Optional. Another server." } } },
        "dependencies": { "left-pad": "1.3.0" },
        "nodes": [contract()]
    }] });
    std::fs::write(root.join("index.json"), index.to_string()).unwrap();
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[tokio::test]
async fn search_finds_a_connector_by_its_words_and_only_when_every_word_matches() {
    let catalog = fresh_dir("search");
    write_catalog(&catalog, "0.2.0", HANDLER);
    let from = catalog.to_str().unwrap();
    let app = fresh_dir("search-app");

    let found = run(
        &app,
        &["catalog", "search", "uptime", "ping", "--from", from],
    )
    .await
    .unwrap();
    assert!(
        found.contains("pinger@0.2.0  [dev]  Ping a service"),
        "{found}"
    );
    assert!(
        found.contains("pinger/ping@1  Pings the pinger service"),
        "{found}"
    );
    let none = run(
        &app,
        &["catalog", "search", "ping", "slack", "--from", from],
    )
    .await
    .unwrap();
    assert!(none.starts_with("No connector"), "{none}");
    let all = run(&app, &["catalog", "search", "--from", from])
        .await
        .unwrap();
    assert!(all.contains("pinger@0.2.0"), "{all}");
    let missing = app.join("no-catalog-here");
    let err = run(
        &app,
        &["catalog", "search", "--from", missing.to_str().unwrap()],
    )
    .await;
    assert_eq!(err.unwrap_err().code, "catalog_unreachable");
}

#[tokio::test]
async fn add_ejects_the_nodes_pins_them_and_says_what_to_bind() {
    let catalog = fresh_dir("add");
    write_catalog(&catalog, "0.2.0", HANDLER);
    let from = catalog.to_str().unwrap();
    let app = fresh_dir("add-app");
    run(&app, &["init", "--runtimes", "runtime.wasi"])
        .await
        .unwrap();

    let err = run(&app, &["add", "connector", "pinger@0.1.0", "--from", from])
        .await
        .unwrap_err();
    assert_eq!(err.code, "connector_version_not_found");
    let err = run(&app, &["add", "connector", "pingr", "--from", from])
        .await
        .unwrap_err();
    assert_eq!(err.code, "connector_not_found");
    assert!(err.message.contains("it has: pinger"), "{}", err.message);

    let out = run(&app, &["add", "connector", "pinger@0.2.0", "--from", from])
        .await
        .unwrap();
    assert!(out.contains("Added pinger@0.2.0"), "{out}");
    assert!(
        out.contains("blokctl connection add pinger --name pinger --field token=..."),
        "{out}"
    );
    assert!(
        !out.contains("apiBase"),
        "optional fields are not asked for: {out}"
    );
    assert!(
        out.contains("left-pad@1.3.0") && out.contains("bun install"),
        "{out}"
    );
    assert!(out.contains("Enabled runtime.bun"), "{out}");
    let handler = app.join("nodes/v1/pinger/ping/ping.ts");
    assert_eq!(std::fs::read_to_string(&handler).unwrap(), HANDLER);
    assert!(
        !app.join("README.md").exists()
            || !std::fs::read_to_string(app.join("README.md"))
                .unwrap()
                .contains("# pinger")
    );
    let lock = read_json(&app.join("blok.lock"));
    assert_eq!(lock["connectors"]["pinger"]["version"], "0.2.0");
    assert_eq!(lock["connectors"]["pinger"]["source"], from);
    assert!(
        lock["connectors"]["pinger"]["integrity"]
            .as_str()
            .unwrap()
            .starts_with("sha256:")
    );
    assert_eq!(
        read_json(&app.join("package.json"))["dependencies"]["left-pad"],
        "1.3.0"
    );
    run(&app, &["check"]).await.unwrap();

    let again = run(&app, &["add", "connector", "pinger", "--from", from])
        .await
        .unwrap_err();
    assert_eq!(
        again.code, "block_file_exists",
        "an add never overwrites the app's files"
    );
}

#[tokio::test]
async fn upgrade_keeps_the_apps_edits_and_remove_keeps_what_it_changed() {
    let catalog = fresh_dir("upgrade");
    write_catalog(&catalog, "0.2.0", HANDLER);
    let from = catalog.to_str().unwrap();
    let app = fresh_dir("upgrade-app");
    run(&app, &["init", "--runtimes", "runtime.bun"])
        .await
        .unwrap();
    run(&app, &["add", "connector", "pinger", "--from", from])
        .await
        .unwrap();

    let handler = app.join("nodes/v1/pinger/ping/ping.ts");
    let ours = HANDLER.replacen("// pinger/ping@1", "// pinger/ping@1 (ours: logs)", 1);
    std::fs::write(&handler, &ours).unwrap();
    let upstream = HANDLER.replace(
        "return { pong: input.text };",
        "return { pong: String(input.text) };",
    );
    write_catalog(&catalog, "0.3.0", &upstream);

    let out = run(&app, &["upgrade", "connector", "pinger", "--from", from])
        .await
        .unwrap();
    assert!(
        out.contains("Upgraded pinger (0.2.0 -> 0.3.0): 1 clean, 1 merged, 0 conflict(s)"),
        "{out}"
    );
    let merged = std::fs::read_to_string(&handler).unwrap();
    assert!(
        merged.contains("(ours: logs)") && merged.contains("String(input.text)"),
        "{merged}"
    );
    assert_eq!(
        read_json(&app.join("blok.lock"))["connectors"]["pinger"]["version"],
        "0.3.0"
    );

    let out = run(&app, &["remove", "connector", "pinger"]).await.unwrap();
    assert!(
        out.contains("Removed pinger: 1 file(s); kept 1 you edited"),
        "{out}"
    );
    assert!(handler.exists(), "the edited handler stays");
    assert!(!app.join("nodes/v1/pinger/ping/ping.contract.json").exists());
    assert!(
        read_json(&app.join("blok.lock"))
            .get("connectors")
            .is_none()
    );
}
