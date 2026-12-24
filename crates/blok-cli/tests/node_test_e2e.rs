//! `blokctl test`: the tests a node carries beside its contract (`<name>.test.json`), run in the
//! node's own worker on a fresh database with only the test's connections.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use blok_cli::{Cli, execute_cli};
use blok_domain::HostOs;
use blok_engine::FakeBinaryProbe;
use clap::Parser;
use serde_json::Value;

fn fresh_dir(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("blok-node-test-e2e-{label}-{nanos}"));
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

const PAY_CONTRACT: &str = r#"{
  "id": "shop/pay@1",
  "description": "Marks an order paid and answers the PSP key it used.",
  "input": { "type": "object", "properties": { "orderId": { "type": "string" } }, "required": ["orderId"] },
  "output": {
    "type": "object",
    "properties": { "ok": { "type": "boolean" }, "key": { "type": "string" } },
    "required": ["ok"],
    "additionalProperties": false
  },
  "errors": ["order_not_found"],
  "effects": ["db"],
  "connections": { "psp": { "provider": "psp" } }
}"#;

const PAY_HANDLER: &str = r#"export default async function execute(input, ctx) {
  const [r] = await ctx.sql([{ sql: "UPDATE orders SET paid = 1 WHERE id = ?", params: [input.orderId] }]);
  if ((r.rowsAffected ?? r.rows_affected ?? 0) === 0) {
    throw Object.assign(new Error("no such order"), { code: "order_not_found" });
  }
  return { ok: true, key: ctx.connections.psp.key };
}
"#;

const PAY_TEST: &str = r#"{
  "node": "shop/pay@1",
  "connections": { "psp": { "key": "sk_test_1" } },
  "setup": [{ "sql": "INSERT INTO orders (id, total) VALUES (?, ?)", "params": ["o1", 10] }],
  "cases": [
    {
      "name": "pays",
      "input": { "orderId": "o1" },
      "expect": {
        "output": { "ok": true, "key": "sk_test_1" },
        "sql": [{ "sql": "SELECT paid FROM orders WHERE id = ?", "params": ["o1"], "rows": [{ "paid": 1 }] }]
      }
    },
    {
      "name": "a case's connection replaces the file's",
      "input": { "orderId": "o1" },
      "connections": { "psp": { "key": "sk_case" } },
      "expect": { "output": { "key": "sk_case" } }
    },
    { "name": "refuses an unknown order", "input": { "orderId": "zz" }, "expect": { "error": "order_not_found" } }
  ]
}"#;

#[tokio::test]
async fn new_node_ships_a_test_and_blokctl_test_runs_it_with_db_and_connections() {
    let root = fresh_dir("journey");
    cli(&root, &["init", "shop", "--runtimes", "runtime.nodejs"])
        .await
        .unwrap();
    let dir = root.join("shop");
    let made = cli(&dir, &["new", "node", "shop/echo@1", "--runtime", "nodejs"])
        .await
        .unwrap();
    assert!(made.contains("echo.test.json"), "{made}");
    assert!(dir.join("nodes/v1/greet/greet.test.json").is_file());

    std::fs::create_dir_all(dir.join("migrations")).unwrap();
    std::fs::write(
        dir.join("migrations/0001_orders.sql"),
        "CREATE TABLE orders (id TEXT PRIMARY KEY, total INTEGER NOT NULL, paid INTEGER NOT NULL DEFAULT 0);\n",
    )
    .unwrap();
    let pay = dir.join("nodes/v1/pay");
    std::fs::create_dir_all(&pay).unwrap();
    std::fs::write(pay.join("pay.contract.json"), PAY_CONTRACT).unwrap();
    std::fs::write(pay.join("pay.mjs"), PAY_HANDLER).unwrap();
    std::fs::write(pay.join("pay.test.json"), PAY_TEST).unwrap();
    // A secret the tests must never read.
    cli(
        &dir,
        &[
            "connection",
            "add",
            "psp",
            "--name",
            "psp",
            "--field",
            "key=sk_live_secret",
        ],
    )
    .await
    .unwrap();

    let out = cli(&dir, &["test", "--json"]).await.unwrap();
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["failed"], 0, "{out}");
    assert_eq!(report["passed"], 5, "{out}");
    assert!(!out.contains("sk_live_secret"), "{out}");

    // A filter runs only the matching node; an untested node is listed.
    let bare = dir.join("nodes/v1/bare");
    std::fs::create_dir_all(&bare).unwrap();
    std::fs::write(
        bare.join("bare.contract.json"),
        r#"{"id":"shop/bare@1","input":{},"output":{"type":"object","additionalProperties":false}}"#,
    )
    .unwrap();
    let only = cli(&dir, &["test", "shop/pay"]).await.unwrap();
    assert!(only.contains("3 passed, 0 failed, 1 test files"), "{only}");
    assert!(only.contains("shop/bare@1"), "{only}");

    // A wrong expectation fails the command and says where.
    let broken = PAY_TEST.replace(
        r#""output": { "key": "sk_case" }"#,
        r#""output": { "key": "nope" }"#,
    );
    std::fs::write(pay.join("pay.test.json"), broken).unwrap();
    let err = cli(&dir, &["test", "pay"]).await.unwrap_err();
    assert_eq!(err.code, "node_tests_failed");
    assert!(
        err.message
            .contains("output.key: want \"nope\", got \"sk_case\""),
        "{}",
        err.message
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// BLOK-291: a node that only marks rows (`db.touch`) finds the tables the migrations made.
#[tokio::test]
async fn a_node_that_only_touches_sees_the_migrations() {
    let root = fresh_dir("touch");
    cli(&root, &["init", ".", "--runtimes", "runtime.nodejs"])
        .await
        .unwrap();
    let write = |path: &str, text: &str| {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        "migrations/0001_keys.sql",
        "CREATE TABLE keys (id TEXT PRIMARY KEY, used INTEGER);",
    );
    write(
        "nodes/v1/used/used.contract.json",
        r#"{"id":"keys/used@1","input":{"type":"object"},"effects":["db.touch"],
            "output":{"type":"object","additionalProperties":false}}"#,
    );
    write(
        "nodes/v1/used/used.mjs",
        "export default async function execute(_, ctx) { await ctx.sql('UPDATE keys SET used = 1', []); return {}; }",
    );
    write(
        "nodes/v1/used/used.test.json",
        r#"{"node":"keys/used@1","cases":[{"name":"marks","input":{},"expect":{"output":{}}}]}"#,
    );
    let out = cli(&root, &["test", "keys/used"]).await.unwrap();
    assert!(out.contains("1 passed, 0 failed"), "{out}");
    let _ = std::fs::remove_dir_all(&root);
}
