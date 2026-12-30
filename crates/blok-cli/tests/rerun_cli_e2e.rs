//! BLOK-417: `blokctl rerun` makes a new run in the project database, linked to the one that ended,
//! for a worker to take.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use blok_cli::{Cli, execute_cli};
use blok_domain::{BlokError, HostOs};
use blok_engine::{FakeBinaryProbe, RunJournal, RunStatus};
use blok_store_sql::SqlStore;
use clap::Parser;
use serde_json::{Value, json};

async fn cli(dir: &Path, args: &[&str]) -> Result<String, BlokError> {
    let args = std::iter::once(&"blokctl").chain(args);
    let probe = FakeBinaryProbe::new(HostOs::Linux).with_binary("node", "v26.0.0");
    Box::pin(execute_cli(Cli::parse_from(args), dir, &probe)).await
}

/// An app whose only workflow writes a token, which an ended run does not keep.
async fn project() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-rerun-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    cli(&dir, &["init", "--runtimes", "runtime.wasi"])
        .await
        .unwrap();
    let write = |path: &str, text: String| {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        "migrations/0001_notes.sql",
        "CREATE TABLE notes (body TEXT NOT NULL);".to_owned(),
    );
    write(
        "queries/notes/add.sql",
        "INSERT INTO notes (body) VALUES (:body)".to_owned(),
    );
    let params = json!({ "body": "${request.body.token}" });
    let workflow = json!({ "name": "notes/add", "version": "1.0.0", "steps": [
        { "name": "added", "node": "db/write@1",
          "inputs": { "query": "notes/add", "params": params },
          "undo": [{ "name": "back", "node": "db/write@1",
              "inputs": { "query": "notes/add", "params": params } }] }] });
    write("workflows/v1/notes/add/add.json", workflow.to_string());
    dir
}

#[tokio::test]
async fn rerun_makes_a_new_run_from_an_ended_one() {
    let dir = project().await;
    let db = format!("sqlite://{}?mode=rwc", dir.join("served.sqlite").display());
    let id = "workflows/notes/add@1";
    let input = r#"{"token":"t1"}"#;
    let first = ["run", id, "--run-id", "r1", "--input", input, "--db", &db];
    cli(&dir, &first).await.unwrap();

    let dry = cli(&dir, &["rerun", "r1", "--dry-run", "--db", &db])
        .await
        .unwrap();
    assert!(dry.contains("These steps act again: added"), "{dry}");
    assert!(dry.contains("Needs /body/token"), "{dry}");
    let err = cli(&dir, &["rerun", "r1", "--db", &db]).await.unwrap_err();
    assert_eq!(err.code, "input_not_kept");

    let again = [
        "rerun",
        "r1",
        "--fill",
        "/body/token=t2",
        "--key",
        "k",
        "--json",
        "--db",
        &db,
    ];
    let said: Value = serde_json::from_str(&cli(&dir, &again).await.unwrap()).unwrap();
    assert_eq!(
        (&said["retryOf"], &said["created"]),
        (&json!("r1"), &json!(true))
    );
    let twice: Value = serde_json::from_str(&cli(&dir, &again).await.unwrap()).unwrap();
    assert_eq!(
        (&twice["runId"], &twice["created"]),
        (&said["runId"], &json!(false))
    );

    // For a person it says which steps act again before there is a new run, and so even when one is refused.
    let missing = run_blokctl(&dir, &["rerun", "r1", "--db", &db]);
    assert!(
        missing.contains("These steps act again: added"),
        "{missing}"
    );
    assert!(missing.contains("input_not_kept"), "{missing}");

    let store = SqlStore::connect(&db).await.unwrap();
    let run = store
        .get_run(said["runId"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!((run.status, run.lease.owner), (RunStatus::Running, None));
    assert_eq!(run.input["body"]["token"], "t2");
    let of = run.retry_of.unwrap();
    assert_eq!(
        (of.run_id.as_str(), of.by.as_deref()),
        ("r1", Some("blokctl"))
    );
    store.close().await;
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the program itself prints beside its answer.
fn run_blokctl(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_blokctl"))
        .arg("--cwd")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stderr).into_owned()
}
