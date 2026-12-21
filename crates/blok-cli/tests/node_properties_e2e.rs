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

/// Whether `program arg` runs here (a language's toolchain is installed).
fn runs(program: &str, arg: &str) -> bool {
    std::process::Command::new(program)
        .arg(arg)
        .output()
        .is_ok_and(|out| out.status.success())
}

/// (folder, file, toolchain probe, compiled, source).
type ClockHandler = (
    &'static str,
    &'static str,
    (&'static str, &'static str),
    bool,
    &'static str,
);

/// One handler per language reading the clock its own way. Each answers `{ "at": <ctx.now> }`.
const CLOCK_HANDLERS: [ClockHandler; 11] = [
    (
        "stamp-ts",
        "stamp-ts.ts",
        ("node", "--version"),
        false,
        "export default async function execute(_input: unknown, ctx: { now: number }) {\n  return { at: ctx.now };\n}\n",
    ),
    (
        "stamp-rb",
        "stamp-rb.rb",
        ("ruby", "--version"),
        false,
        "def execute(input, ctx)\n  { \"at\" => ctx[\"now\"] }\nend\n",
    ),
    (
        "stamp-php",
        "stamp-php.php",
        ("php", "--version"),
        false,
        "<?php\nreturn function (array $input, array $ctx): array {\n    return ['at' => $ctx['now']];\n};\n",
    ),
    (
        "stamp-ex",
        "stamp-ex.ex",
        ("elixir", "--version"),
        false,
        "defmodule Nodes.Clock.StampEx do\n  def execute(_input, ctx), do: %{\"at\" => ctx[\"now\"]}\nend\n",
    ),
    (
        "stamp-go",
        "stamp-go.go",
        ("go", "version"),
        true,
        "package handler\n\nimport \"blokworker/blok\"\n\nfunc Execute(input map[string]any, ctx map[string]any) (any, error) {\n\treturn map[string]any{\"at\": blok.CtxOf(ctx).Now}, nil\n}\n",
    ),
    (
        "stamp-rs",
        "stamp-rs.rs",
        ("cargo", "--version"),
        true,
        "use serde_json::{Value, json};\n\npub fn execute(_input: Value, ctx: Ctx) -> Result<Value, BlokError> {\n    Ok(json!({ \"at\": ctx.now }))\n}\n",
    ),
    (
        "stamp-java",
        "stamp-java.java",
        ("javac", "-version"),
        true,
        "import blok.Blok;\nimport java.util.Map;\n\nfinal class StampJava {\n    static Object execute(Map<String, Object> input, Map<String, Object> ctx) {\n        return Map.of(\"at\", Blok.ctx(ctx).now());\n    }\n}\n",
    ),
    (
        "stamp-kt",
        "stamp-kt.kt",
        ("kotlinc", "-version"),
        true,
        "import blok.Blok\n\nfun execute(input: Map<String, Any?>, ctx: Map<String, Any?>): Any? {\n    return mapOf(\"at\" to Blok.ctx(ctx).now())\n}\n",
    ),
    (
        "stamp-cs",
        "stamp-cs.cs",
        ("dotnet", "--version"),
        true,
        "using System.Text.Json.Nodes;\n\npublic static class StampCs\n{\n    public static object Execute(JsonObject input, JsonObject ctx)\n    {\n        return new Dictionary<string, object?> { [\"at\"] = BlokCtx.Of(ctx).Now };\n    }\n}\n",
    ),
    (
        "stamp-swift",
        "stamp-swift.swift",
        ("swift", "--version"),
        true,
        "import Blok\nimport Foundation\n\nfunc execute(_ input: [String: Any], _ ctx: [String: Any]) throws -> Any {\n    return [\"at\": Ctx(ctx).now]\n}\n",
    ),
    (
        "stamp-dart",
        "stamp-dart.dart",
        ("dart", "--version"),
        true,
        "import 'package:blok/blok.dart';\n\nMap<String, Object?> execute(Map<String, dynamic> input, Map<String, dynamic> ctx) {\n  return {'at': Ctx(ctx).now};\n}\n",
    ),
];

/// BLOK-189: every language reads the bench's clock (`ctx.now`, or its typed ctx's `now`), so a
/// test file's `now` and a property over it hold in any of them. Interpreted languages run when
/// their toolchain is installed, compiled ones with `BLOK_POLYGLOT_E2E=1` too; a language named
/// by `BLOK_POLYGLOT_REQUIRE` fails instead of being skipped.
#[tokio::test]
async fn every_language_reads_the_clock_a_test_file_fixes() {
    let root = fresh_dir("clock-langs");
    cli(&root, &["init", "clk", "--runtimes", "runtime.nodejs"])
        .await
        .unwrap();
    let dir = root.join("clk");
    let compiled_on = std::env::var("BLOK_POLYGLOT_E2E").as_deref() == Ok("1");
    let mut ran = Vec::new();
    for (folder, file, (program, arg), compiled, source) in CLOCK_HANDLERS {
        let lang = folder.trim_start_matches("stamp-");
        if (compiled && !compiled_on) || !runs(program, arg) {
            assert!(
                lang == "ts" || !blok_triggers::polyglot_required(lang_slug(lang)),
                "{lang} is required but {program} is not installed or compiled workers are off"
            );
            eprintln!("skip {lang}");
            continue;
        }
        let id = format!("clock/{folder}@1");
        write_node(
            &dir,
            folder,
            &[
                (&format!("{folder}.contract.json"), &clock_contract(&id)),
                (file, source),
                (&format!("{folder}.test.json"), &clock_test(&id)),
            ],
        );
        ran.push(lang);
    }
    if ran.is_empty() {
        return;
    }
    let out = cli(&dir, &["test", "--properties", "--cases", "3", "clock/"])
        .await
        .unwrap();
    // Two cases and one property per node.
    let want = format!("{} passed, 0 failed", ran.len() * 3);
    assert!(out.contains(&want), "{ran:?}: {out}");
}

fn lang_slug(short: &str) -> &str {
    match short {
        "rb" => "ruby",
        "ex" => "elixir",
        "rs" => "rust",
        "kt" => "kotlin",
        "cs" => "csharp",
        other => other,
    }
}

fn clock_contract(id: &str) -> String {
    json!({
        "id": id,
        "input": { "type": "object", "properties": {}, "additionalProperties": false },
        "output": { "type": "object", "required": ["at"], "additionalProperties": false,
                    "properties": { "at": { "type": "integer" } } },
        "errors": [], "effects": [],
        "properties": [{ "name": "the clock is the bench's", "holds": "output.at == 1767225600000" }]
    })
    .to_string()
}

fn clock_test(id: &str) -> String {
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
}
