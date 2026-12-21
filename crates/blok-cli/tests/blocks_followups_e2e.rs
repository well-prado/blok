//! Blocks v2 follow-ups on a real app: `@blok/ledger` 1.1 (hold sweep, balanced property inputs,
//! `doctor --reuse` clean), `@blok/audit` 1.1 and `@blok/auth` 3.1, each ejected by `blokctl add
//! block` and run by `blokctl test --properties` in its own worker.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use blok_cli::{Cli, execute_cli};
use blok_domain::HostOs;
use blok_engine::FakeBinaryProbe;
use clap::Parser;
use serde_json::Value;

fn fresh_root(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("blok-blocks-e2e-{label}-{nanos}"));
    std::fs::create_dir_all(&root).unwrap();
    root
}

async fn cli(dir: &Path, args: &[&str]) -> Result<String, blok_domain::BlokError> {
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    execute_cli(
        Cli::parse_from(full),
        dir,
        &FakeBinaryProbe::new(HostOs::Linux).with_binary("node", "22.12.0"),
    )
    .await
}

async fn app_with(label: &str, block: &[&str]) -> PathBuf {
    let root = fresh_root(label);
    cli(&root, &["init", "app", "--runtimes", "runtime.nodejs"])
        .await
        .unwrap();
    let dir = root.join("app");
    let mut args = vec!["add", "block"];
    args.extend_from_slice(block);
    cli(&dir, &args).await.unwrap();
    dir
}

async fn sql(dir: &Path, statement: &str) -> Vec<Value> {
    use blok_engine::{SqlGateway, SqlStatement};
    let dsn = format!(
        "sqlite://{}?mode=rwc",
        dir.join(".blok/dev.sqlite").display()
    );
    let store = blok_store_sql::SqlStore::connect(&dsn).await.unwrap();
    let statement = SqlStatement {
        sql: statement.to_owned(),
        params: vec![],
        expect: None,
    };
    store
        .run(&[statement])
        .await
        .unwrap()
        .into_iter()
        .flat_map(|r| r.rows)
        .map(Value::Object)
        .collect()
}

#[tokio::test]
async fn ledger_sweeps_expired_holds_and_checks_postings_on_balanced_inputs() {
    let dir = app_with("ledger", &["@blok/ledger", "--db", "sql"]).await;
    cli(&dir, &["check"]).await.unwrap();
    let reuse = cli(&dir, &["doctor", "--reuse"]).await.unwrap();
    assert!(!reuse.contains("builtin_queue"), "{reuse}");
    cli(&dir, &["migrate", "up"]).await.unwrap();
    for (id, expires, status) in [
        ("h_old", "'2020-01-01T00:00:00.000Z'", "open"),
        ("h_live", "'2999-01-01T00:00:00.000Z'", "open"),
        ("h_forever", "NULL", "open"),
        ("h_done", "'2020-01-01T00:00:00.000Z'", "captured"),
    ] {
        sql(&dir, &format!(
            "INSERT INTO blok_ledger_holds (id, idempotency_key, request_hash, account, currency, amount, status, expires_at, created_at) VALUES ('{id}', 'k_{id}', 'x', 'acct', 'BRL', 100, '{status}', {expires}, '2019-01-01T00:00:00.000Z')"
        ))
        .await;
    }
    let out = cli(&dir, &["run", "workflows/ledger/expire-holds@1"])
        .await
        .unwrap();
    assert!(out.contains("h_old") && !out.contains("h_live"), "{out}");
    let rows = sql(&dir, "SELECT id, status FROM blok_ledger_holds ORDER BY id").await;
    let status: Vec<(String, String)> = rows
        .iter()
        .map(|r| {
            (
                r["id"].as_str().unwrap().to_owned(),
                r["status"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        status,
        [
            ("h_done", "captured"),
            ("h_forever", "open"),
            ("h_live", "open"),
            ("h_old", "released")
        ]
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
    );

    let props = cli(&dir, &["test", "--properties", "ledger/post"])
        .await
        .unwrap();
    let held: u32 = props
        .split("held on ")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .and_then(|n| n.parse().ok())
        .unwrap();
    // Without `balance` the generated lines almost never add up to zero (19 postings in 200).
    assert!(held >= 50, "{props}");
}
