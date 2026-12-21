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

const CLOCK_CONTRACT: &str = r#"{
  "id": "time/stamp@1",
  "description": "Answers the instant its call started (ctx.now).",
  "input": { "type": "object", "properties": { "label": { "type": "string" } } },
  "output": {
    "type": "object",
    "properties": { "now": { "type": "integer" } },
    "required": ["now"],
    "additionalProperties": false
  },
  "properties": [{ "name": "it sees the file's clock", "holds": "output.now == 1767225600000" }]
}"#;

const CLOCK_TEST: &str = r#"{
  "node": "time/stamp@1",
  "clock": "2026-01-01T00:00:00Z",
  "cases": [
    { "name": "the file's clock", "input": {}, "expect": { "output": { "now": 1767225600000 } } },
    {
      "name": "a case's own clock",
      "clock": "2026-01-01T00:01:00.500-03:00",
      "input": {},
      "expect": { "output": { "now": 1767236460500 } }
    },
    { "name": "back to the file's clock", "input": {}, "expect": { "output": { "now": 1767225600000 } } }
  ]
}"#;

/// A test file's `clock` (and a case's own) fixes `ctx.now` in JavaScript and Python handlers,
/// and in the property calls of `--properties`; a clock that is not RFC 3339 is refused.
#[tokio::test]
async fn a_test_file_clock_fixes_ctx_now_in_every_case_and_property() {
    let root = fresh_dir("clock");
    cli(&root, &["init", "clock", "--runtimes", "runtime.nodejs"])
        .await
        .unwrap();
    let dir = root.join("clock");
    let handlers = [
        (
            "stamp",
            "stamp.mjs",
            "export default async function execute(input, ctx) {\n  return { now: ctx.now };\n}\n",
        ),
        (
            "stamp-py",
            "stamp-py.py",
            "def execute(input, ctx):\n    return {\"now\": ctx[\"now\"]}\n",
        ),
    ];
    for (name, file, body) in handlers {
        let id = format!("time/{name}@1");
        let folder = dir.join("nodes/v1").join(name);
        std::fs::create_dir_all(&folder).unwrap();
        let contract = CLOCK_CONTRACT.replace("time/stamp@1", &id);
        std::fs::write(folder.join(format!("{name}.contract.json")), contract).unwrap();
        std::fs::write(folder.join(file), body).unwrap();
        let test = CLOCK_TEST.replace("time/stamp@1", &id);
        std::fs::write(folder.join(format!("{name}.test.json")), test).unwrap();
    }
    let out = cli(&dir, &["test", "time/", "--properties", "--json"])
        .await
        .unwrap();
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["failed"], 0, "{out}");
    // Three cases and one property, for each language.
    assert_eq!(report["passed"], 8, "{out}");

    let bad = CLOCK_TEST.replace("2026-01-01T00:00:00Z", "new year");
    std::fs::write(dir.join("nodes/v1/stamp/stamp.test.json"), bad).unwrap();
    let err = cli(&dir, &["test", "time/stamp@1"]).await.unwrap_err();
    assert_eq!(err.code, "invalid_node_test", "{err}");
    assert!(err.message.contains("clock"), "{}", err.message);
    let _ = std::fs::remove_dir_all(&root);
}
