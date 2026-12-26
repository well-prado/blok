//! The catalog node standard and family interfaces in `blokctl check` (ADR 0045): a node with a
//! connection declares common error codes and retries outages (warnings, `"standard": "strict"`
//! errors), a node fits the interface it `"implements"`, and blok.json `"providers"` picks the node
//! a step naming an interface runs.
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
    let dir = std::env::temp_dir().join(format!("blok-family-e2e-{label}-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn run(dir: &Path, args: &[&str]) -> Result<String, BlokError> {
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("bun", "1.4.5");
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    execute_cli(Cli::parse_from(full), dir, &probe).await
}

fn write(dir: &Path, rel: &str, text: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn mail_contract(id: &str, required: &[&str], extra: &Value) -> String {
    let mut contract = json!({
        "id": id,
        "implements": "email/send@1",
        "input": { "type": "object", "additionalProperties": false, "required": required,
            "properties": { "to": { "type": "array", "items": { "type": "string" } },
                "from": { "type": "string" }, "subject": { "type": "string" },
                "template": { "type": "string" } } },
        "output": { "type": "object", "additionalProperties": false, "required": ["id", "provider"],
            "properties": { "id": { "type": "string" }, "provider": { "type": "string" } } },
        "errors": [],
        "effects": ["email"]
    });
    if let (Value::Object(base), Value::Object(more)) = (&mut contract, extra) {
        base.extend(more.clone());
    }
    contract.to_string()
}

const HANDLER: &str = "export default async function execute(input, ctx) { return { id: \"1\", provider: \"x\" }; }\n";

fn set_blok_json(dir: &Path, key: &str, value: Value) {
    let path = dir.join("blok.json");
    let mut doc: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    doc[key] = value;
    std::fs::write(&path, doc.to_string()).unwrap();
}

async fn project(label: &str) -> PathBuf {
    let dir = fresh_dir(label);
    run(&dir, &["init", ".", "--runtimes", "runtime.bun"])
        .await
        .unwrap();
    let both = ["to", "from", "subject"];
    write(
        &dir,
        "nodes/v1/smtp/send/send.contract.json",
        &mail_contract("smtp/send-email@1", &both, &json!({})),
    );
    write(&dir, "nodes/v1/smtp/send/send.mjs", HANDLER);
    write(
        &dir,
        "nodes/v1/postal/send/send.contract.json",
        &mail_contract("postal/send-email@1", &both, &json!({})),
    );
    write(&dir, "nodes/v1/postal/send/send.mjs", HANDLER);
    write(
        &dir,
        "workflows/v1/mail/mail.json",
        &json!({ "name": "mail", "version": "1.0.0",
            "trigger": { "http": { "method": "POST", "path": "/mail" } },
            "steps": [{ "name": "send", "node": "email/send@1",
                "inputs": { "to": ["a@example.com"], "from": "b@example.com", "subject": "hi" } }],
            "result": { "provider": "${send.provider}" } })
        .to_string(),
    );
    dir
}

#[tokio::test]
async fn a_step_names_an_interface_and_blok_json_picks_the_provider() {
    let dir = project("providers").await;
    let err = run(&dir, &["check"]).await.unwrap_err().message;
    assert!(err.contains("interface_without_provider"), "{err}");
    assert!(
        err.contains("postal/send-email@1, smtp/send-email@1"),
        "{err}"
    );

    set_blok_json(
        &dir,
        "providers",
        json!({ "email/send@1": "smtp/send-email@1" }),
    );
    let ok = run(&dir, &["check"]).await.unwrap();
    assert!(ok.contains("Check OK"), "{ok}");
    set_blok_json(
        &dir,
        "providers",
        json!({ "email/send@1": "postal/send-email@1" }),
    );
    assert!(run(&dir, &["check"]).await.is_ok());

    set_blok_json(&dir, "providers", json!({ "email/send@1": "data/map@1" }));
    let err = run(&dir, &["check"]).await.unwrap_err().message;
    assert!(
        err.contains("not a node of this project that implements it"),
        "{err}"
    );
}

#[tokio::test]
async fn a_node_that_claims_an_interface_must_fit_it() {
    let dir = project("implements").await;
    set_blok_json(
        &dir,
        "providers",
        json!({ "email/send@1": "smtp/send-email@1" }),
    );
    write(
        &dir,
        "nodes/v1/postal/send/send.contract.json",
        &mail_contract("postal/send-email@1", &["to", "template"], &json!({})),
    );
    let err = run(&dir, &["check"]).await.unwrap_err().message;
    assert!(err.contains("requires the input \"template\""), "{err}");

    write(
        &dir,
        "nodes/v1/postal/send/send.contract.json",
        &mail_contract(
            "postal/send-email@1",
            &["to"],
            &json!({ "implements": "mail/zap@1" }),
        ),
    );
    let err = run(&dir, &["check"]).await.unwrap_err().message;
    assert!(
        err.contains("\"mail/zap@1\", which is not a known interface"),
        "{err}"
    );

    // The project may bring an interface of its own.
    write(
        &dir,
        "interfaces/mail/zap@1.json",
        &json!({ "id": "mail/zap@1", "input": { "type": "object", "properties": { "to": {} } },
            "output": { "type": "object" } })
        .to_string(),
    );
    assert!(run(&dir, &["check"]).await.is_ok());
}

#[tokio::test]
async fn a_provider_declares_common_errors_and_retries_outages() {
    let dir = project("standard").await;
    set_blok_json(
        &dir,
        "providers",
        json!({ "email/send@1": "smtp/send-email@1" }),
    );
    write(
        &dir,
        "nodes/v1/postal/send/send.contract.json",
        &mail_contract(
            "postal/send-email@1",
            &["to", "from", "subject"],
            &json!({ "connections": { "postal": { "provider": "postal" } },
                "errors": ["rate_limited", "bounced", "postal_unreachable", "postal_suppressed"] }),
        ),
    );
    let ok = run(&dir, &["check"]).await.unwrap();
    assert!(ok.contains("Standard: 3 warning(s)"), "{ok}");
    assert!(ok.contains("\"bounced\" is neither a common code"), "{ok}");
    assert!(ok.contains("\"postal_unreachable\" renames"), "{ok}");
    assert!(
        ok.contains("\"rate_limited\" means nothing was done"),
        "{ok}"
    );
    assert!(!ok.contains("postal_suppressed"), "{ok}");

    set_blok_json(&dir, "standard", json!("strict"));
    let err = run(&dir, &["check"]).await.unwrap_err().message;
    assert!(err.contains("\"bounced\" is neither"), "{err}");
    set_blok_json(&dir, "standard", json!("off"));
    let ok = run(&dir, &["check"]).await.unwrap();
    assert!(!ok.contains("Standard:"), "{ok}");
}

/// BLOK-398: the codes our own blocks were released with ask nothing of the app, not even under
/// `"standard": "strict"`; one the app adds to a block's node still does.
#[tokio::test]
async fn an_official_block_brings_no_standard_warning() {
    let dir = project("blocks").await;
    for block in [
        &[
            "add",
            "block",
            "@blok/auth",
            "--db",
            "sql",
            "--with",
            "oidc",
        ][..],
        &[
            "add",
            "block",
            "@blok/audit",
            "--db",
            "sql",
            "--with",
            "ship",
        ][..],
        &["add", "block", "@blok/mail", "--db", "smtp"][..],
    ] {
        run(&dir, block).await.unwrap();
    }
    let providers = json!({ "email/send@1": "smtp/send-email@1" });
    set_blok_json(&dir, "providers", providers);
    set_blok_json(&dir, "standard", json!("strict"));
    run(&dir, &["check"]).await.unwrap();

    let file = dir.join("nodes/v2/mail/send/send.contract.json");
    let mut contract: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    contract["errors"]
        .as_array_mut()
        .unwrap()
        .push(json!("bounced"));
    std::fs::write(&file, contract.to_string()).unwrap();
    let err = run(&dir, &["check"]).await.unwrap_err().message;
    assert!(err.contains("\"bounced\" is neither"), "{err}");
}
