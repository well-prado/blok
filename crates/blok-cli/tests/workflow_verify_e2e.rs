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
        "tags": { "order": "${request.body.order}", "card": "${request.body.cardNumber}" },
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
    assert!(warned.contains("never keeps its tag \"card\""), "{warned}");
    assert!(!warned.contains("its tag \"order\""), "{warned}");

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

#[tokio::test]
async fn check_refuses_a_channel_rule_that_cannot_decide() {
    let root = fresh_dir("channels");
    cli(&root, &["init", "wiki", "--runtimes", "runtime.nodejs"])
        .await
        .unwrap();
    let dir = root.join("wiki");
    let rule = |id: &str, effects: &[&str]| {
        let mut doc = contract(id, effects, &["no_page"]);
        doc["input"] = json!({ "type": "object", "additionalProperties": false,
            "required": ["channel", "caller"],
            "properties": { "channel": { "type": "string" }, "caller": { "type": ["object", "null"] } } });
        doc["output"] = json!({ "type": "object", "additionalProperties": false,
            "required": ["read", "write"],
            "properties": { "read": { "type": "boolean" }, "write": { "type": "boolean" } } });
        doc
    };
    node(&dir, "channel", &rule("pages/channel@1", &["db.read"]));
    node(&dir, "writes", &rule("pages/writes@1", &["db"]));
    node(&dir, "mute", &contract("pages/mute@1", &[], &[]));

    let rules = json!({ "authorize": { "page:": "pages/channel@1" } });
    set_blok_json(&dir, "realtime", rules);
    cli(&dir, &["check"]).await.unwrap();
    let profile = std::fs::read_to_string(dir.join(".blok/runtime-profile.json")).unwrap();
    let profile: Value = serde_json::from_str(&profile).unwrap();
    assert_eq!(profile["realtime"], true);

    let rules = json!({ "authorize": {
        "a:": "pages/writes@1", "b:": "pages/mute@1", "c:": "pages/none@1" } });
    set_blok_json(&dir, "realtime", rules);
    let refused = cli(&dir, &["check"]).await.unwrap_err().message;
    for why in [
        "\"a:\": \"pages/writes@1\" declares the effect \"db\"; a channel rule may only read",
        "\"b:\": \"pages/mute@1\" must return a required \"read\" and \"write\" (boolean)",
        "\"c:\": \"pages/none@1\" is not a known node",
    ] {
        assert!(refused.contains(why), "{why}: {refused}");
    }
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test]
async fn check_refuses_a_socketio_endpoint_it_cannot_serve() {
    let root = fresh_dir("sockets");
    cli(&root, &["init", "jobs", "--runtimes", "runtime.nodejs"])
        .await
        .unwrap();
    let dir = root.join("jobs");
    let answering = |id: &str, effects: &[&str], output: Value| {
        let mut doc = contract(id, effects, &["no_job"]);
        doc["input"] = json!({ "type": "object" });
        doc["output"] =
            json!({ "type": "object", "additionalProperties": false, "properties": output });
        doc
    };
    let names = json!({ "type": "array", "items": { "type": "string" } });
    let session = json!({ "session": { "type": "object" } });
    let follow = json!({ "join": names, "ack": {} });
    node(
        &dir,
        "connect",
        &answering("jobs/connect@1", &["db.read"], session.clone()),
    );
    node(
        &dir,
        "follow",
        &answering("jobs/follow@1", &["db.read"], follow),
    );
    node(
        &dir,
        "writes",
        &answering("jobs/writes@1", &["db"], session),
    );

    let endpoint = |namespaces: Value| json!({ "socketio": { "namespaces": namespaces } });
    let good = json!({ "/w": { "connect": "jobs/connect@1", "channels": ["job:"],
        "on": { "follow": "jobs/follow@1" } } });
    set_blok_json(&dir, "realtime", endpoint(good));
    cli(&dir, &["check"]).await.unwrap();

    let bad = json!({ "w": { "connect": "jobs/writes@1", "channels": [""],
        "on": { "follow": "jobs/connect@1", "leave": "jobs/none@1" } } });
    set_blok_json(&dir, "realtime", endpoint(bad));
    let refused = cli(&dir, &["check"]).await.unwrap_err().message;
    for why in [
        "namespace \"w\" must begin with \"/\"",
        "\"channels\" lists how a channel begins",
        "connect: \"jobs/writes@1\" declares the effect \"db\"; a socket node may only read",
        "on \"follow\": \"jobs/connect@1\" returns \"session\", which nothing reads",
        "on \"leave\": \"jobs/none@1\" is not a known node",
    ] {
        assert!(refused.contains(why), "{why}: {refused}");
    }
    std::fs::remove_dir_all(&root).ok();
}
