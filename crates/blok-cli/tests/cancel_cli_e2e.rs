//! BLOK-416: `blokctl cancel` stops a run in the project database, by id or by key.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use blok_cli::{Cli, execute_cli};
use blok_domain::{BlokError, HostOs};
use blok_engine::{FakeBinaryProbe, RunJournal, RunRecord, RunStatus};
use blok_store_sql::SqlStore;
use clap::Parser;
use serde_json::{Value, json};

async fn cli(dir: &Path, args: &[&str]) -> Result<String, BlokError> {
    let args = ["blokctl", "cancel"].iter().chain(args);
    let probe = FakeBinaryProbe::new(HostOs::Linux);
    execute_cli(Cli::parse_from(args), dir, &probe).await
}

fn queued(id: &str, key: &str) -> RunRecord {
    RunRecord {
        run_id: id.to_owned(),
        workflow_id: "workflows/orders/ship@1".to_owned(),
        status: RunStatus::Queued,
        input: json!({}),
        output: None,
        error: None,
        wakeup_step_key: None,
        wakeup_at_ms: None,
        created_at_ms: 1_000,
        updated_at_ms: 1_000,
        lease: blok_engine::RunLease::default(),
        plan_hash: None,
        auth: None,
        run_key: Some(key.to_owned()),
        parent_run_id: None,
        abandoned: None,
        retry_of: None,
        cancel: None,
        facts: blok_engine::RunFacts::default(),
        waited_ms: 0,
    }
}

#[tokio::test]
async fn cancel_stops_a_run_in_the_project_database() {
    let dir = std::env::temp_dir().join(format!("blok-cancel-cli-{}", std::process::id()));
    std::fs::create_dir_all(dir.join(".blok")).unwrap();
    let dsn = format!(
        "sqlite://{}?mode=rwc",
        dir.join(".blok/dev.sqlite").display()
    );
    let store = SqlStore::connect(&dsn).await.unwrap();
    for (id, key) in [("r1", "order-1"), ("r2", "order-2"), ("r3", "order-3")] {
        store.start_child(&queued(id, key)).await.unwrap();
    }

    let said = cli(&dir, &["r1", "--reason", "wrong order"]).await.unwrap();
    assert!(said.starts_with("Run r1 "), "{said}");
    let run = store.get_run("r1").await.unwrap().unwrap();
    let asked = run.cancel.unwrap();
    assert_eq!(run.status, RunStatus::Unwinding);
    assert_eq!(
        (asked.reason.as_str(), asked.by.as_deref()),
        ("wrong order", Some("blokctl"))
    );
    assert!(asked.undo);

    let args = [
        "--key",
        "order-2",
        "--reason",
        "again",
        "--no-undo",
        "--json",
    ];
    let said: Value = serde_json::from_str(&cli(&dir, &args).await.unwrap()).unwrap();
    assert_eq!(
        said,
        json!({ "run": "r2", "status": "cancelling", "children": [] })
    );
    let run = store.get_run("r2").await.unwrap().unwrap();
    assert!(!run.cancel.unwrap().undo);

    for (args, code) in [
        (vec!["nobody", "--reason", "x"], "run_not_found"),
        (vec!["r3", "--reason", " "], "invalid_input"),
        (vec!["--reason", "x"], "invalid_input"),
    ] {
        assert_eq!(cli(&dir, &args).await.unwrap_err().code, code, "{args:?}");
    }
    let run = store.get_run("r3").await.unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Queued);
    store.close().await;
    let _ = std::fs::remove_dir_all(&dir);
}
