//! `blokctl test` runs a workflow's `<name>.test.json` through the app's own router (auth, body
//! schema, status map) on a fresh database, and `--junit` writes the report for CI (BLOK-12/14).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use blok_cli::{Cli, execute_cli};
use blok_domain::HostOs;
use blok_engine::FakeBinaryProbe;
use clap::Parser;

fn fresh_dir(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("blok-wf-test-e2e-{label}-{nanos}"));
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

const CREATE_TEST: &str = r#"{
  "cases": [
    { "name": "anonymous is refused", "request": { "body": { "title": "a" } }, "expect": { "status": 401 } },
    { "name": "the body schema refuses a number", "request": { "auth": "alice", "body": { "title": 7 } }, "expect": { "status": 422 } },
    {
      "name": "creates the caller's note",
      "request": { "auth": "alice", "body": { "title": "hello" } },
      "expect": {
        "status": 201,
        "body": { "title": "hello" },
        "sql": [{ "sql": "SELECT owner, title FROM notes", "rows": [{ "owner": "alice", "title": "hello" }] }]
      }
    }
  ]
}"#;

const GET_TEST: &str = r#"{
  "setup": [{ "sql": "INSERT INTO notes (id, owner, title) VALUES ('n1', 'alice', 'mine')" }],
  "cases": [
    { "name": "reads it", "request": { "auth": "alice", "path": "/notes/n1" }, "expect": { "status": 200, "body": { "title": "mine" } } },
    { "name": "another user gets 404", "request": { "auth": "bob", "path": "/notes/n1" }, "expect": { "status": 404 } },
    { "name": "a wrong expectation fails", "request": { "auth": "alice", "path": "/notes/n1" }, "expect": { "status": 418 } }
  ]
}"#;

#[tokio::test]
async fn workflow_tests_go_through_the_router_and_report_junit() {
    let root = fresh_dir("notes");
    cli(&root, &["new", "app", "--blueprint", "api"])
        .await
        .unwrap();
    let app = root.join("app");
    let notes = app.join("workflows/v1/notes");
    std::fs::write(notes.join("create/create.test.json"), CREATE_TEST).unwrap();
    // The project still checks with the test files beside the workflows.
    cli(&app, &["check"]).await.unwrap();
    let out = cli(&app, &["test", "notes/create"]).await.unwrap();
    assert!(out.contains("3 passed, 0 failed"), "{out}");

    std::fs::write(notes.join("get/get.test.json"), GET_TEST).unwrap();
    let junit = app.join("out/junit.xml");
    let err = cli(
        &app,
        &["test", "notes/", "--junit", junit.to_str().unwrap()],
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "node_tests_failed");
    assert!(
        err.message.contains("expected status 418"),
        "{}",
        err.message
    );
    assert!(
        err.message.contains("5 passed, 1 failed"),
        "{}",
        err.message
    );
    let xml = std::fs::read_to_string(junit).unwrap();
    assert!(xml.contains("tests=\"6\" failures=\"1\""), "{xml}");
    assert!(
        xml.contains("<failure message=\"expected status 418\">"),
        "{xml}"
    );
}

/// `blokctl test --faults` (CLOUD-37) runs a blueprint route under every fault of the kit on its
/// real nodes: a crash around its insert, the insert delivered twice, a lost lease, and a failure.
#[tokio::test]
async fn faults_run_a_route_under_every_fault_of_the_kit() {
    let root = fresh_dir("faults");
    cli(&root, &["new", "app", "--blueprint", "api"])
        .await
        .unwrap();
    let app = root.join("app");
    let args = [
        "test",
        "--faults",
        "workflows/notes/create@1",
        "--input",
        r#"{"body":{"title":"x"}}"#,
        "--auth",
        "alice",
    ];
    let out = cli(&app, &args).await.unwrap();
    assert!(out.contains("clean run completed"), "{out}");
    assert!(out.contains("5 fault plans, 0 broken"), "{out}");
    assert!(
        out.contains("ok   crash after step #1 -> completed"),
        "{out}"
    );

    let mut as_json = args.to_vec();
    as_json.push("--json");
    let report: serde_json::Value =
        serde_json::from_str(&cli(&app, &as_json).await.unwrap()).unwrap();
    assert_eq!(report["steps"], 1);
    assert_eq!(report["outcomes"].as_array().unwrap().len(), 5);

    // Without a caller the route's own step fails, and the report says why.
    let anonymous = cli(&app, &args[..5]).await.unwrap();
    assert!(anonymous.contains("clean run failed"), "{anonymous}");
    assert!(anonymous.contains("clean run error:"), "{anonymous}");
}
