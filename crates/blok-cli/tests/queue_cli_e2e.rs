//! `blokctl queue ls | dead | retry` read and repair the dead letters of queue model 2
//! (ADR 0051) in the project database.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use blok_cli::{Cli, execute_cli};
use blok_domain::HostOs;
use blok_engine::{DeadReason, DispatchItem, DispatchStore, FakeBinaryProbe};
use clap::Parser;
use serde_json::json;

fn fresh_dir(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("blok-queue-cli-{label}-{nanos}"));
    std::fs::create_dir_all(dir.join(".blok")).unwrap();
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

fn job(id: &str) -> DispatchItem {
    DispatchItem {
        id: id.to_owned(),
        queue: "emails".to_owned(),
        payload: json!({ "to": "a@example.test" }),
        created_at_ms: 1_000,
        ..DispatchItem::default()
    }
}

async fn seed(dir: &Path) {
    let dsn = format!(
        "sqlite://{}?mode=rwc",
        dir.join(".blok/dev.sqlite").display()
    );
    let store = blok_store_sql::SqlStore::connect(&dsn).await.unwrap();
    store.enqueue(&job("job-a")).await.unwrap();
    store.enqueue(&job("job-b")).await.unwrap();
    let claimed = store
        .claim_ranked("emails", "w1", 60_000, 2_000)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, "job-a");
    let moved = store
        .dead_letter(
            "job-a",
            "w1",
            DeadReason::Failed,
            &json!({ "code": "provider_rejected" }),
            3_000,
        )
        .await
        .unwrap();
    assert!(moved);
    store.close().await;
}

#[tokio::test]
async fn queue_commands_list_and_redrive_dead_letters() {
    let dir = fresh_dir("redrive");
    seed(&dir).await;

    let ls = cli(&dir, &["queue", "ls"]).await.unwrap();
    assert!(ls.contains("Queues ("), "{ls}");
    let row = ls.lines().find(|l| l.contains("emails")).unwrap();
    let cols: Vec<&str> = row.split_whitespace().collect();
    assert_eq!(&cols[1..5], &["1", "0", "0", "1"], "{ls}");

    let json_ls = cli(&dir, &["queue", "ls", "--json"]).await.unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&json_ls).unwrap();
    assert_eq!(parsed["queues"][0]["dead"], 1, "{json_ls}");

    let dead = cli(&dir, &["queue", "dead"]).await.unwrap();
    assert!(dead.contains("job-a"), "{dead}");
    assert!(dead.contains("failed"), "{dead}");
    assert!(dead.contains("provider_rejected"), "{dead}");

    let retry = cli(&dir, &["queue", "retry", "job-a", "nope"])
        .await
        .unwrap();
    assert!(retry.contains("1 dead letter(s) back"), "{retry}");
    assert!(
        retry.contains("Not found among the dead letters: nope"),
        "{retry}"
    );

    let ls = cli(&dir, &["queue", "ls"]).await.unwrap();
    let row = ls.lines().find(|l| l.contains("emails")).unwrap();
    let cols: Vec<&str> = row.split_whitespace().collect();
    assert_eq!(&cols[1..5], &["2", "0", "0", "0"], "{ls}");

    let empty = cli(&dir, &["queue", "dead"]).await.unwrap();
    assert!(empty.contains("No dead letters"), "{empty}");

    let refused = cli(&dir, &["queue", "retry"]).await.unwrap_err();
    assert!(refused.to_string().contains("--all <queue>"), "{refused}");
    let _ = std::fs::remove_dir_all(&dir);
}

async fn get(app: axum::Router, uri: &str) -> (u16, serde_json::Value) {
    use tower::ServiceExt;
    let req = axum::http::Request::builder()
        .uri(uri)
        .body(axum::body::Body::empty())
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

/// CLOUD-6: the servers hand Studio their queue store; in production only a `blok:studio` token
/// reaches it.
#[tokio::test]
async fn studio_reads_the_queues_of_the_server() {
    let dir = fresh_dir("studio");
    cli(&dir, &["init"]).await.unwrap();
    let probe =
        std::sync::Arc::new(FakeBinaryProbe::new(HostOs::Linux).with_binary("node", "22.12.0"))
            as std::sync::Arc<dyn blok_engine::HostBinaryProbe>;
    let dev = blok_cli::commands::dev::build_project_dev_server(&dir, None, probe.clone())
        .await
        .unwrap()
        .into_router();
    let (status, body) = get(dev, "/__blok/api/queues").await;
    assert_eq!(status, 200, "{body}");
    assert!(body["queues"].is_array(), "{body}");

    let prod = blok_cli::commands::dev::build_project_prod_server(
        &dir,
        Some("a-long-enough-test-secret-for-hs256-0123456789"),
        true,
        None,
        probe,
    )
    .await
    .unwrap()
    .into_router();
    let (status, _) = get(prod, "/__blok/api/queues").await;
    assert_eq!(status, 401);
    let _ = std::fs::remove_dir_all(&dir);
}
