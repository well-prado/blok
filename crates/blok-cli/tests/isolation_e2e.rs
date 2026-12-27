//! Node isolation in `blokctl check`: a node's code imports only its own folder and what its
//! contract declares in `"uses"`; a shared folder becomes a module with a `module.json`; under
//! `blok.json` `"isolation": "strict"` an undeclared import fails the check.
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

use blok_cli::{Cli, execute_cli};
use blok_domain::{BlokError, HostOs};
use blok_engine::FakeBinaryProbe;
use clap::Parser;
use serde_json::{Value, json};

fn fresh_dir(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("blok-isolation-e2e-{label}-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn run(dir: &Path, args: &[&str]) -> Result<String, BlokError> {
    let probe = FakeBinaryProbe::new(HostOs::MacOs)
        .with_binary("bun", "1.4.5")
        .with_binary("python3", "3.12.0");
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    execute_cli(Cli::parse_from(full), dir, &probe).await
}

fn contract(id: &str, uses: &Value) -> String {
    json!({
        "id": id,
        "input": { "type": "object" },
        "output": { "type": "object", "additionalProperties": false, "properties": {} },
        "errors": [],
        "effects": [],
        "uses": uses
    })
    .to_string()
}

fn write(dir: &Path, rel: &str, text: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

const PAY_TS: &str = r#"import { cents } from "../lib/money";
import { z } from "zod";
import { createHash } from "node:crypto";
import { fee } from "./fee";
import type { Handler } from "../../../../.blok/node";
// import { nope } from "../../../elsewhere";
const html = `<input name="from" value="${1}">`;
export default async function execute(input, ctx) { return {}; }
"#;

const TAX_PY: &str = "from ..lib import money\nimport json\nimport requests\nfrom .rates import RATE\n\ndef execute(input, ctx):\n    return {}\n";

/// A project with two nodes reaching into `nodes/v1/shop/lib/` and two third-party packages.
async fn project(label: &str) -> PathBuf {
    let dir = fresh_dir(label);
    run(&dir, &["init", ".", "--runtimes", "runtime.wasi"])
        .await
        .unwrap();
    write(
        &dir,
        "nodes/v1/shop/pay/pay.contract.json",
        &contract("shop/pay@1", &json!({})),
    );
    write(&dir, "nodes/v1/shop/pay/pay.ts", PAY_TS);
    write(&dir, "nodes/v1/shop/pay/fee.ts", "export const fee = 1;\n");
    write(
        &dir,
        "nodes/v1/shop/tax/tax.contract.json",
        &contract("shop/tax@1", &json!({})),
    );
    write(&dir, "nodes/v1/shop/tax/tax.py", TAX_PY);
    write(&dir, "nodes/v1/shop/tax/rates.py", "RATE = 1\n");
    write(
        &dir,
        "nodes/v1/shop/lib/money.ts",
        "export const cents = (n) => n * 100;\n",
    );
    write(&dir, "nodes/v1/shop/lib/money.py", "CENTS = 100\n");
    dir
}

#[tokio::test]
async fn check_warns_about_imports_that_leave_the_node_folder() {
    let dir = project("warn").await;
    let out = run(&dir, &["check"]).await.unwrap();
    assert!(out.contains("Isolation: 4 warning(s)"), "{out}");
    assert!(
        out.contains(
            "warning: nodes/v1/shop/pay/pay.ts:1: shop/pay@1 imports \"../lib/money\", outside its folder"
        ),
        "{out}"
    );
    assert!(
        out.contains(
            "pay.ts:2: shop/pay@1 imports package \"zod\", which its contract does not declare"
        ),
        "{out}"
    );
    assert!(
        out.contains("tax.py:1: shop/tax@1 imports \"../lib\", outside its folder"),
        "{out}"
    );
    assert!(
        out.contains("tax.py:3: shop/tax@1 imports package \"requests\""),
        "{out}"
    );
    // Its own files, the generated types, built-ins, comments and HTML in strings are fine.
    for quiet in [
        "./fee",
        ".blok/node",
        "node:crypto",
        "elsewhere",
        "json",
        "rates",
        "value=",
    ] {
        assert!(!out.contains(&format!("\"{quiet}")), "{quiet}: {out}");
    }
}

#[tokio::test]
async fn a_declared_module_and_declared_packages_keep_the_check_clean() {
    let dir = project("clean").await;
    write(
        &dir,
        "nodes/v1/shop/lib/module.json",
        r#"{ "id": "shop/lib@1" }"#,
    );
    let out = run(&dir, &["check"]).await.unwrap();
    assert!(
        out.contains("imports \"../lib/money\" from module shop/lib@1 without declaring it: add \"shop/lib@1\""),
        "{out}"
    );

    let pay_uses = json!({ "modules": ["shop/lib@1"], "packages": { "zod": "^3.23.0" } });
    write(
        &dir,
        "nodes/v1/shop/pay/pay.contract.json",
        &contract("shop/pay@1", &pay_uses),
    );
    write(
        &dir,
        "nodes/v1/shop/tax/requirements.txt",
        "requests>=2.32\n",
    );
    let tax_uses = json!({ "modules": ["shop/lib@1"] });
    write(
        &dir,
        "nodes/v1/shop/tax/tax.contract.json",
        &contract("shop/tax@1", &tax_uses),
    );
    let out = run(&dir, &["check"]).await.unwrap();
    assert!(out.starts_with("Check OK"), "{out}");
    assert!(!out.contains("Isolation"), "{out}");
}

#[tokio::test]
async fn strict_mode_fails_the_check_and_a_missing_module_is_reported() {
    let dir = project("strict").await;
    let mut blok: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("blok.json")).unwrap()).unwrap();
    blok["isolation"] = json!("strict");
    std::fs::write(dir.join("blok.json"), blok.to_string()).unwrap();
    let pay_uses = json!({ "modules": ["shop/money@1"] });
    write(
        &dir,
        "nodes/v1/shop/pay/pay.contract.json",
        &contract("shop/pay@1", &pay_uses),
    );

    let err = run(&dir, &["check"]).await.unwrap_err();
    assert_eq!(err.code, "workflow_check_failed");
    assert!(
        err.message.contains(
            "nodes/v1/shop/pay: shop/pay@1 declares module shop/money@1 in uses, and no module.json has that id"
        ),
        "{}",
        err.message
    );
    assert!(
        err.message
            .contains("pay.ts:1: shop/pay@1 imports \"../lib/money\""),
        "{}",
        err.message
    );

    blok["isolation"] = json!("off");
    std::fs::write(dir.join("blok.json"), blok.to_string()).unwrap();
    write(
        &dir,
        "nodes/v1/shop/pay/pay.contract.json",
        &contract("shop/pay@1", &json!({})),
    );
    let out = run(&dir, &["check"]).await.unwrap();
    assert!(!out.contains("Isolation"), "{out}");
}

#[tokio::test]
async fn a_module_s_own_code_is_held_to_the_same_rule() {
    let dir = project("module").await;
    write(
        &dir,
        "lib/money/module.json",
        r#"{ "id": "money@1", "uses": { "packages": { "big.js": "^6" } } }"#,
    );
    write(
        &dir,
        "lib/money/index.ts",
        "import Big from \"big.js\";\nimport { x } from \"../../nodes/v1/shop/pay/fee\";\n",
    );
    let out = run(&dir, &["check"]).await.unwrap();
    assert!(
        out.contains("lib/money/index.ts:2: module money@1 imports \"../../nodes/v1/shop/pay/fee\", outside its folder"),
        "{out}"
    );
    assert!(!out.contains("\"big.js\""), "{out}");
}

/// PHP and Elixir nodes share one worker: a name two files declare fails there, and only there, so
/// the check says it. A namespace keeps them apart, and a class may have a function's name.
#[tokio::test]
async fn a_name_two_php_or_elixir_files_declare_is_reported() {
    let dir = fresh_dir("names");
    run(&dir, &["init", ".", "--runtimes", "runtime.wasi"])
        .await
        .unwrap();
    for (node, ext, text) in [
        (
            "a",
            "php",
            "<?php\nfunction rate() { return 1; }\nclass Tax {}\nreturn fn ($i, $c) => [];\n",
        ),
        (
            "b",
            "php",
            "<?php\n\nfunction Rate() { return 2; }\nfunction tax() {}\nreturn fn ($i, $c) => [];\n",
        ),
        (
            "c",
            "php",
            "<?php\nnamespace C;\nfunction rate() { return 3; }\nreturn fn ($i, $c) => [];\n",
        ),
        (
            "d",
            "ex",
            "defmodule Rates do\n  defmodule Inner do\n  end\nend\n",
        ),
        ("e", "ex", "defmodule Rates do\nend\n"),
    ] {
        let id = format!("shop/{node}@1");
        write(
            &dir,
            &format!("nodes/v1/{node}/{node}.contract.json"),
            &contract(&id, &json!({})),
        );
        write(&dir, &format!("nodes/v1/{node}/{node}.{ext}"), text);
    }
    let out = run(&dir, &["check"]).await.unwrap();
    let found: Vec<&str> = out.lines().filter(|l| l.contains(": declares ")).collect();
    assert_eq!(found.len(), 2, "{out}");
    assert!(
        found[0].contains("nodes/v1/b/b.php:3: declares Rate(), which nodes/v1/a/a.php:2 declares"),
        "{out}"
    );
    assert!(
        found[1].contains("nodes/v1/e/e.ex:1: declares Rates, which nodes/v1/d/d.ex:1 declares"),
        "{out}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
