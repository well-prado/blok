//! What BLOK writes into a new project passes BLOK's own checks (BLOK-284): every official block,
//! with every feature, on every adapter with a database, and every blueprint. `check`, `doctor
//! --workflows` and `test --properties` on `SQLite`, and on Postgres with `BLOK_TEST_POSTGRES_URL`.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};

use blok_cli::{Cli, execute_cli};
use blok_domain::HostOs;
use blok_engine::FakeBinaryProbe;
use clap::Parser;

/// `(adapter, features)`: the block takes most of a run's time, so it has an app of its own.
const AUTH: [(&str, &str); 2] = [
    (
        "sql",
        "code,magic-link,api-keys,totp,oidc,social,passkeys,provider",
    ),
    ("memory", ""),
];

const OTHERS: [(&str, &str, &str); 12] = [
    ("@blok/approvals", "sql", ""),
    ("@blok/audit", "sql", "ship"),
    ("@blok/billing", "sql", ""),
    ("@blok/flags", "sql", ""),
    ("@blok/ledger", "sql", ""),
    ("@blok/mail", "resend", ""),
    ("@blok/notifications", "sql", ""),
    ("@blok/privacy", "sql", ""),
    ("@blok/queue", "sql", ""),
    ("@blok/storage", "s3", ""),
    ("@blok/teams", "sql", ""),
    ("@blok/webhooks", "sql", ""),
];

const IN_MEMORY: [(&str, &str, &str); 7] = [
    ("@blok/billing", "memory", ""),
    ("@blok/mail", "smtp", ""),
    ("@blok/notifications", "memory", ""),
    ("@blok/queue", "memory", ""),
    ("@blok/storage", "local", ""),
    ("@blok/teams", "memory", ""),
    ("@blok/webhooks", "memory", ""),
];

fn fresh_root(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("blok-checks-e2e-{label}-{nanos}"));
    std::fs::create_dir_all(&root).unwrap();
    root
}

async fn cli(dir: &Path, args: &[&str]) -> String {
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    let probe = FakeBinaryProbe::new(HostOs::Linux).with_binary("node", "22.12.0");
    Box::pin(execute_cli(Cli::parse_from(full), dir, &probe))
        .await
        .unwrap_or_else(|e| panic!("blokctl {}: [{}] {}", args.join(" "), e.code, e.message))
}

async fn app_with(label: &str, blocks: &[(&str, &str, &str)]) -> PathBuf {
    let root = fresh_root(label);
    cli(&root, &["init", "app", "--runtimes", "runtime.nodejs"]).await;
    let dir = root.join("app");
    for (block, adapter, features) in blocks {
        let mut args = vec!["add", "block", block, "--db", adapter];
        if !features.is_empty() {
            args.extend(["--with", features]);
        }
        cli(&dir, &args).await;
    }
    cli(&dir, &["check"]).await;
    cli(&dir, &["doctor", "--workflows"]).await;
    dir
}

/// Runs every node's test and properties on `SQLite`, and on Postgres when there is a server.
async fn test_everywhere(dir: &Path) {
    cli(dir, &["test", "--properties"]).await;
    if let Ok(server) = std::env::var("BLOK_TEST_POSTGRES_URL") {
        cli(dir, &["test", "--properties", "--db", &server]).await;
    }
    let _ = std::fs::remove_dir_all(dir.parent().unwrap());
}

#[tokio::test]
async fn auth_passes_its_own_checks() {
    for (adapter, features) in AUTH {
        let dir = app_with("auth", &[("@blok/auth", adapter, features)]).await;
        test_everywhere(&dir).await;
    }
}

#[tokio::test]
async fn the_other_blocks_pass_their_own_checks() {
    let dir = app_with("others", &OTHERS).await;
    test_everywhere(&dir).await;
}

/// The agent's model is a catalog node: a scripted one stands in for it.
#[tokio::test]
async fn the_agent_passes_its_own_checks() {
    let root = fresh_root("agent");
    cli(&root, &["init", "app", "--runtimes", "runtime.nodejs"]).await;
    let dir = root.join("app");
    let model = dir.join("nodes/v1/openai/chat");
    std::fs::create_dir_all(&model).unwrap();
    for (name, text) in [
        ("chat.mjs", include_str!("agent_model/chat.mjs")),
        (
            "chat.contract.json",
            include_str!("agent_model/chat.contract.json"),
        ),
        ("chat.test.json", include_str!("agent_model/chat.test.json")),
    ] {
        std::fs::write(model.join(name), text).unwrap();
    }
    cli(&dir, &["add", "block", "@blok/agent", "--db", "openai"]).await;
    let said = cli(&dir, &["check"]).await;
    assert!(!said.contains("Verify:"), "{said}");
    cli(&dir, &["doctor", "--workflows"]).await;
    test_everywhere(&dir).await;
}

#[tokio::test]
async fn the_blocks_that_keep_nothing_pass_their_own_checks() {
    let dir = app_with("memory", &IN_MEMORY).await;
    cli(&dir, &["test"]).await;
}

#[tokio::test]
async fn every_blueprint_passes_the_workflow_lint() {
    let root = fresh_root("blueprints");
    for blueprint in ["api", "saas", "internal-tool", "event-pipeline"] {
        cli(&root, &["new", blueprint, "--blueprint", blueprint]).await;
        cli(&root.join(blueprint), &["doctor", "--workflows"]).await;
    }
    let _ = std::fs::remove_dir_all(root);
}
