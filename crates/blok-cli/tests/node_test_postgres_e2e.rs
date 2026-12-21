//! `blokctl test --db` and `blokctl prove --db`: a node whose migrations are written for Postgres
//! only gets a fresh database on the server the flag names, migrated, and dropped afterwards.
//! Runs only with `BLOK_TEST_POSTGRES_URL` (a login that may CREATE DATABASE).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use blok_cli::{Cli, execute_cli};
use blok_domain::HostOs;
use blok_engine::{FakeBinaryProbe, SqlGateway, SqlStatement};
use blok_store_sql::SqlStore;
use clap::Parser;
use serde_json::{Value, json};

fn fresh_dir(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("blok-pg-bench-e2e-{label}-{nanos}"));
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

/// SQLite refuses `GENERATED ALWAYS AS IDENTITY`, so only a Postgres bench can migrate this.
const MIGRATION: &str = "CREATE TABLE notes (\n  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,\n  \
                         body jsonb NOT NULL,\n  cents bigint NOT NULL CHECK (cents > 0)\n);\n";

const CONTRACT: &str = r#"{
  "id": "notes/add@1",
  "input": {
    "type": "object", "additionalProperties": false, "required": ["text", "cents"],
    "properties": { "text": { "type": "string" }, "cents": { "type": "integer", "minimum": 1 } }
  },
  "output": {
    "type": "object", "additionalProperties": false, "required": ["id", "cents"],
    "properties": { "id": { "type": "integer" }, "cents": { "type": "integer" } }
  },
  "errors": [],
  "effects": ["db"],
  "properties": [{ "name": "keeps the amount", "holds": "output.cents == input.cents" }]
}"#;

const HANDLER: &str = r#"export default async function execute(input, ctx) {
  const [r] = await ctx.sql([{
    sql: "INSERT INTO notes (body, cents) VALUES ($1::text::jsonb, $2) RETURNING id, cents",
    params: [JSON.stringify({ text: input.text }), input.cents],
  }]);
  return { id: Number(r.rows[0].id), cents: Number(r.rows[0].cents) };
}
"#;

const TEST: &str = r#"{
  "node": "notes/add@1",
  "generate": {
    "type": "object", "required": ["text", "cents"],
    "properties": { "text": { "type": "string", "maxLength": 8 }, "cents": { "type": "integer", "minimum": 1, "maximum": 100000 } }
  },
  "cases": [{
    "name": "adds a note",
    "input": { "text": "hi", "cents": 250 },
    "expect": {
      "output": { "id": 1, "cents": 250 },
      "sql": [{ "sql": "SELECT body->>'text' AS text FROM notes", "rows": [{ "text": "hi" }] }]
    }
  }]
}"#;

async fn scratch_databases_left(server: &str) -> i64 {
    let store = SqlStore::connect_external(server, 1).await.unwrap();
    let statement: SqlStatement = serde_json::from_value(json!({
        "sql": "SELECT count(*)::bigint AS n FROM pg_database WHERE datname LIKE $1",
        "params": [format!("blok_test_{}_%", std::process::id())],
    }))
    .unwrap();
    let results = store.run(&[statement]).await.unwrap();
    let rows = serde_json::to_value(&results).unwrap();
    rows[0]["rows"][0]["n"].as_i64().unwrap()
}

#[tokio::test]
async fn a_postgres_only_node_is_tested_on_a_fresh_database_that_is_dropped() {
    let Ok(server) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        eprintln!(
            "skipped: set BLOK_TEST_POSTGRES_URL to a Postgres login that may CREATE DATABASE"
        );
        return;
    };
    let root = fresh_dir("notes");
    cli(&root, &["init", "notes", "--runtimes", "runtime.nodejs"])
        .await
        .unwrap();
    let dir = root.join("notes");
    std::fs::create_dir_all(dir.join("migrations")).unwrap();
    std::fs::write(dir.join("migrations/0001_notes.sql"), MIGRATION).unwrap();
    let node = dir.join("nodes/v1/add");
    std::fs::create_dir_all(&node).unwrap();
    std::fs::write(node.join("add.contract.json"), CONTRACT).unwrap();
    std::fs::write(node.join("add.mjs"), HANDLER).unwrap();
    std::fs::write(node.join("add.test.json"), TEST).unwrap();

    // On SQLite the migration itself fails, so the file fails as its setup.
    let sqlite = cli(&dir, &["test", "notes/add"]).await.unwrap_err();
    assert!(sqlite.message.contains("(setup)"), "{}", sqlite.message);

    let out = cli(
        &dir,
        &[
            "test",
            "notes/add",
            "--properties",
            "--json",
            "--db",
            &server,
        ],
    )
    .await
    .unwrap();
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["failed"], 0, "{out}");
    assert_eq!(report["passed"], 2, "{out}");
    assert_eq!(scratch_databases_left(&server).await, 0);

    // A failing case still drops its database.
    std::fs::write(
        node.join("add.test.json"),
        TEST.replace("\"id\": 1", "\"id\": 7"),
    )
    .unwrap();
    let failed = cli(&dir, &["test", "notes/add", "--db", &server])
        .await
        .unwrap_err();
    assert!(failed.message.contains("want 7"), "{}", failed.message);
    assert_eq!(scratch_databases_left(&server).await, 0);

    // A URL that is not Postgres is refused before any case runs.
    let wrong = cli(&dir, &["test", "notes/add", "--db", "sqlite://x.db"])
        .await
        .unwrap_err();
    assert!(wrong.message.contains("postgres://"), "{}", wrong.message);
}
