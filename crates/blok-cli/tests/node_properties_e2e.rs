//! `blokctl test --properties` (ADR 0040): contract properties checked on generated inputs in the
//! node's own worker, and a breaking input shrunk to the smallest one.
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
    let dir = std::env::temp_dir().join(format!("blok-properties-e2e-{label}-{nanos}"));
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

/// A payment split: the merchant gets the gross minus the platform fee, in integer cents.
const SPLIT_CONTRACT: &str = r#"{
  "id": "pay/split@1",
  "input": {
    "type": "object",
    "required": ["grossCents", "feePercent"],
    "properties": {
      "grossCents": { "type": "integer", "minimum": 1, "maximum": 100000000 },
      "feePercent": { "type": "integer", "minimum": 0, "maximum": 100 }
    }
  },
  "output": {
    "type": "object",
    "required": ["postings"],
    "additionalProperties": false,
    "properties": {
      "postings": { "type": "array", "items": {
        "type": "object", "additionalProperties": false, "required": ["account", "amount"],
        "properties": { "account": { "type": "string" }, "amount": { "type": "integer" } } } }
    }
  },
  "errors": [],
  "effects": [],
  "properties": [
    { "name": "postings add up to the gross", "holds": "sum(output.postings[*].amount) == input.grossCents" },
    { "name": "no negative posting", "holds": "all(output.postings, it.amount >= 0)" },
    { "name": "no fee when the rate is zero", "when": "input.feePercent == 0",
      "holds": "output.postings[1].amount == 0", "errors": "forbidden" }
  ]
}"#;

const SPLIT_TS: &str = r#"export default async function execute(input: { grossCents: number; feePercent: number }) {
  const fee = Math.floor((input.grossCents * input.feePercent) / 100);
  const merchant = input.grossCents - fee;
  return { postings: [{ account: "merchant", amount: merchant }, { account: "platform", amount: fee }] };
}
"#;

/// The same split with the classic bug: both sides rounded down, so a cent goes missing.
const SPLIT_TS_BROKEN: &str = r#"export default async function execute(input: { grossCents: number; feePercent: number }) {
  const fee = Math.floor((input.grossCents * input.feePercent) / 100);
  const merchant = Math.floor((input.grossCents * (100 - input.feePercent)) / 100);
  return { postings: [{ account: "merchant", amount: merchant }, { account: "platform", amount: fee }] };
}
"#;

/// Splits a total into `parts` shares that differ by at most one cent.
const ALLOCATE_CONTRACT: &str = r#"{
  "id": "money/share@1",
  "input": {
    "type": "object",
    "required": ["totalCents", "parts"],
    "properties": {
      "totalCents": { "type": "integer", "minimum": 0, "maximum": 1000000 },
      "parts": { "type": "integer", "minimum": 1, "maximum": 12 }
    }
  },
  "output": {
    "type": "object", "required": ["shares"], "additionalProperties": false,
    "properties": { "shares": { "type": "array", "items": { "type": "integer" } } }
  },
  "errors": [],
  "effects": [],
  "properties": [
    { "name": "shares add up", "holds": "sum(output.shares) == input.totalCents" },
    { "name": "one share per part", "holds": "len(output.shares) == input.parts" },
    { "name": "fair to the cent", "holds": "max(output.shares) - min(output.shares) <= 1" }
  ]
}"#;

const ALLOCATE_PY: &str = "def execute(input, ctx):\n    q, r = divmod(input[\"totalCents\"], input[\"parts\"])\n    return {\"shares\": [q + 1 if i < r else q for i in range(input[\"parts\"])]}\n";

fn write_node(dir: &Path, folder: &str, files: &[(&str, &str)]) {
    let node = dir.join("nodes/v1").join(folder);
    std::fs::create_dir_all(&node).unwrap();
    for (name, text) in files {
        std::fs::write(node.join(name), text).unwrap();
    }
}

#[tokio::test]
async fn properties_hold_in_typescript_and_python_and_a_mutation_is_shrunk() {
    let root = fresh_dir("journey");
    cli(
        &root,
        &[
            "init",
            "pay",
            "--runtimes",
            "runtime.nodejs,runtime.python3",
        ],
    )
    .await
    .unwrap();
    let dir = root.join("pay");
    write_node(
        &dir,
        "split",
        &[
            ("split.contract.json", SPLIT_CONTRACT),
            ("split.ts", SPLIT_TS),
        ],
    );
    write_node(
        &dir,
        "share",
        &[
            ("share.contract.json", ALLOCATE_CONTRACT),
            ("share.py", ALLOCATE_PY),
        ],
    );

    let passed = cli(
        &dir,
        &["test", "--properties", "--cases", "120", "pay/", "money/"],
    )
    .await
    .unwrap();
    assert!(
        passed.contains("ok   property \"postings add up to the gross\""),
        "{passed}"
    );
    assert!(
        passed.contains("ok   property \"fair to the cent\""),
        "{passed}"
    );
    assert!(passed.contains("6 passed, 0 failed"), "{passed}");

    // Without --properties nothing is generated: the nodes only show up as untested.
    let plain = cli(&dir, &["test", "pay/"]).await.unwrap();
    assert!(!plain.contains("property"), "{plain}");

    mutation_is_shrunk_to_the_smallest_input(&dir).await;
}

/// The mutation loses a cent; the shrinker brings the input down to the smallest that shows it.
async fn mutation_is_shrunk_to_the_smallest_input(dir: &Path) {
    std::fs::write(dir.join("nodes/v1/split/split.ts"), SPLIT_TS_BROKEN).unwrap();
    let err = cli(dir, &["test", "--properties", "--json", "pay/split"])
        .await
        .unwrap_err();
    assert_eq!(err.code, "node_tests_failed");
    let report: Value =
        serde_json::from_str(err.message.split_once('\n').map(|(_, rest)| rest).unwrap()).unwrap();
    let cases = report["files"][0]["cases"].as_array().unwrap();
    let sum = cases
        .iter()
        .find(|c| c["name"] == "property \"postings add up to the gross\"")
        .unwrap();
    assert_eq!(sum["ok"], json!(false), "{sum}");
    assert_eq!(sum["seed"], json!(1));
    assert_eq!(
        sum["counterexample"],
        json!({ "grossCents": 1, "feePercent": 1 }),
        "{sum}"
    );
    let no_negative = cases
        .iter()
        .find(|c| c["name"] == "property \"no negative posting\"")
        .unwrap();
    assert_eq!(no_negative["ok"], json!(true), "{no_negative}");
}

#[tokio::test]
async fn a_property_that_does_not_parse_is_refused_when_the_project_loads() {
    let root = fresh_dir("syntax");
    cli(&root, &["init", "bad", "--runtimes", "runtime.nodejs"])
        .await
        .unwrap();
    let dir = root.join("bad");
    let contract = SPLIT_CONTRACT.replace(
        "sum(output.postings[*].amount) == input.grossCents",
        "sum(output.postings[*].amount) = input.grossCents",
    );
    write_node(
        &dir,
        "split",
        &[("split.contract.json", &contract), ("split.ts", SPLIT_TS)],
    );
    let err = cli(&dir, &["check"]).await.unwrap_err();
    assert!(
        err.message
            .contains("property \"postings add up to the gross\": holds"),
        "{err}"
    );
}

/// A test file's `generate` schema narrows the generated inputs, a node that never touches the
/// database runs although the migrations are written for Postgres only, and the report counts
/// outputs apart from declared errors.
#[tokio::test]
async fn a_test_file_narrows_the_inputs_and_a_db_free_node_skips_the_migrations() {
    let root = fresh_dir("generate");
    cli(&root, &["init", "gen", "--runtimes", "runtime.nodejs"])
        .await
        .unwrap();
    let dir = root.join("gen");
    std::fs::create_dir_all(dir.join("migrations")).unwrap();
    std::fs::write(
        dir.join("migrations/0001_pg_only.sql"),
        "CREATE TABLE t (id bigserial PRIMARY KEY, x jsonb);\nALTER TABLE t ALTER COLUMN x SET NOT NULL;\n",
    )
    .unwrap();
    let generate = json!({
        "node": "pay/split@1",
        "generate": {
            "type": "object",
            "required": ["grossCents", "feePercent"],
            "properties": {
                "grossCents": { "type": "integer", "minimum": 1, "maximum": 10 },
                "feePercent": { "type": "integer", "enum": [0] }
            }
        },
        "cases": [{ "name": "no fee", "input": { "grossCents": 5, "feePercent": 0 },
                    "expect": { "output": { "postings": [{ "account": "merchant", "amount": 5 }, { "account": "platform", "amount": 0 }] } } }]
    });
    write_node(
        &dir,
        "split",
        &[
            ("split.contract.json", SPLIT_CONTRACT),
            ("split.ts", SPLIT_TS),
            ("split.test.json", &generate.to_string()),
        ],
    );
    let passed = cli(
        &dir,
        &["test", "--properties", "--cases", "40", "pay/split"],
    )
    .await
    .unwrap();
    assert!(passed.contains("ok   no fee"), "{passed}");
    // Every generated input has no fee, so the `when` of the third property holds on all 40.
    assert!(
        passed.contains("held on 40 outputs (0 declared errors, 0 discarded, seed 1)"),
        "{passed}"
    );
    assert!(passed.contains("4 passed, 0 failed"), "{passed}");
}

/// A test file's `now` fixes the clock a handler reads as `ctx.now` (unix ms), in every case and
/// in every call of `--properties`; a case may move it, and a `now` that does not parse is refused.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_test_file_fixes_the_clock_handlers_read_as_ctx_now() {
    let root = fresh_dir("clock");
    cli(
        &root,
        &[
            "init",
            "clk",
            "--runtimes",
            "runtime.nodejs,runtime.python3",
        ],
    )
    .await
    .unwrap();
    let dir = root.join("clk");
    let contract = |id: &str| {
        json!({
            "id": id,
            "input": { "type": "object", "properties": {}, "additionalProperties": false },
            "output": { "type": "object", "required": ["at"], "additionalProperties": false,
                        "properties": { "at": { "type": "integer" } } },
            "errors": [], "effects": [],
            "properties": [{ "name": "the clock is the bench's", "holds": "output.at == 1767225600000" }]
        })
        .to_string()
    };
    let test = |id: &str| {
        json!({
            "node": id,
            "now": "2026-01-01T00:00:00Z",
            "cases": [
                { "name": "reads the file's now", "input": {}, "expect": { "output": { "at": 1_767_225_600_000_u64 } } },
                { "name": "a case moves it", "now": "2026-01-01T00:00:30Z", "input": {},
                  "expect": { "output": { "at": 1_767_225_630_000_u64 } } }
            ]
        })
        .to_string()
    };
    write_node(
        &dir,
        "stamp-js",
        &[
            ("stamp-js.contract.json", &contract("clock/stamp-js@1")),
            (
                "stamp-js.mjs",
                "export default async function execute(input, ctx) { return { at: ctx.now }; }\n",
            ),
            ("stamp-js.test.json", &test("clock/stamp-js@1")),
        ],
    );
    write_node(
        &dir,
        "stamp-py",
        &[
            ("stamp-py.contract.json", &contract("clock/stamp-py@1")),
            (
                "stamp-py.py",
                "def execute(input, ctx):\n    return {\"at\": ctx[\"now\"]}\n",
            ),
            ("stamp-py.test.json", &test("clock/stamp-py@1")),
        ],
    );
    let out = cli(&dir, &["test", "--properties", "--cases", "5", "clock/"])
        .await
        .unwrap();
    assert!(out.contains("6 passed, 0 failed"), "{out}");
    assert!(out.contains("held on 5 outputs"), "{out}");

    std::fs::write(
        dir.join("nodes/v1/stamp-js/stamp-js.test.json"),
        json!({ "now": "yesterday", "cases": [] }).to_string(),
    )
    .unwrap();
    let err = cli(&dir, &["test", "clock/stamp-js"]).await.unwrap_err();
    assert!(err.message.contains("RFC 3339"), "{}", err.message);
}
