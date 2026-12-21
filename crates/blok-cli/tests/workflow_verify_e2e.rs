//! `blokctl check` runs the workflow verifier (ADR 0041): warnings by default, errors under
//! blok.json `"verify": "strict"`, and a rule a workflow accepts in `"verifyAllow"` is quiet.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use blok_cli::{Cli, execute_cli};
use blok_domain::HostOs;
use blok_engine::FakeBinaryProbe;
use clap::Parser;
use serde_json::{Value, json};

fn fresh_dir(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("blok-verify-e2e-{label}-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn cli(dir: &Path, args: &[&str]) -> Result<String, blok_domain::BlokError> {
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    execute_cli(
        Cli::parse_from(full),
        dir,
        &FakeBinaryProbe::new(HostOs::Linux),
    )
    .await
}

fn node(dir: &Path, name: &str, contract: &Value) {
    let folder = dir.join("nodes/v1").join(name);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join(format!("{name}.contract.json")),
        serde_json::to_string_pretty(contract).unwrap(),
    )
    .unwrap();
    std::fs::write(
        folder.join(format!("{name}.mjs")),
        "export default async function execute() { return {}; }\n",
    )
    .unwrap();
}

fn contract(id: &str, effects: &[&str], errors: &[&str]) -> Value {
    json!({
        "id": id,
        "input": { "type": "object" },
        "output": { "type": "object", "additionalProperties": false, "properties": {} },
        "errors": errors,
        "effects": effects
    })
}

fn set_blok_json(dir: &Path, key: &str, value: Value) {
    let path = dir.join("blok.json");
    let mut doc: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    doc[key] = value;
    std::fs::write(&path, serde_json::to_string_pretty(&doc).unwrap()).unwrap();
}

#[tokio::test]
async fn check_reports_an_effect_without_undo_and_strict_fails_it() {
    let root = fresh_dir("journey");
    cli(&root, &["init", "shop", "--runtimes", "runtime.nodejs"])
        .await
        .unwrap();
    let dir = root.join("shop");
    node(
        &dir,
        "charge",
        &contract("psp/charge@1", &["network", "payment"], &["card_declined"]),
    );
    node(
        &dir,
        "reserve",
        &contract("shop/reserve@1", &["db"], &["out_of_stock"]),
    );
    let workflow = json!({
        "name": "Checkout",
        "trigger": { "http": { "method": "POST", "path": "/checkout",
            "errors": { "card_declined": 402, "out_of_stock": 409 } } },
        "steps": [
            { "name": "charge", "node": "psp/charge@1" },
            { "name": "reserve", "node": "shop/reserve@1" }
        ]
    });
    let folder = dir.join("workflows/v1/checkout");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("checkout.json"), workflow.to_string()).unwrap();

    let warned = cli(&dir, &["check"]).await.unwrap();
    assert!(warned.contains("Verify: 2 warning(s)"), "{warned}");
    assert!(
        warned.contains(
            "workflows/checkout@1 [no-undo] step \"charge\" (network, payment) -> step \"reserve\""
        ),
        "{warned}"
    );
    assert!(warned.contains("[money-guard]"), "{warned}");

    set_blok_json(&dir, "verify", json!("strict"));
    let err = cli(&dir, &["check"]).await.unwrap_err();
    assert_eq!(err.code, "workflow_check_failed");
    assert!(err.message.contains("[no-undo]"), "{err}");

    set_blok_json(
        &dir,
        "verifyAllow",
        json!({ "workflows/checkout@1": ["no-undo", "money-guard"] }),
    );
    let quiet = cli(&dir, &["check"]).await.unwrap();
    assert!(!quiet.contains("Verify:"), "{quiet}");
}
