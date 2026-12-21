//! `blokctl check` on what connectors write: a step answers only for the errors it can raise
//! (BLOK-144), a contract's schema keyword the host does not check is named (BLOK-141), a
//! contract's `errorInputs` names its own errors and inputs, and a step reads a skipped step
//! under the same `if` (BLOK-151).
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
    let dir = std::env::temp_dir().join(format!("blok-check-types-e2e-{label}-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn run(dir: &Path, args: &[&str]) -> Result<String, BlokError> {
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("bun", "1.4.5");
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    execute_cli(Cli::parse_from(full), dir, &probe).await
}

fn write(dir: &Path, rel: &str, value: &Value) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_string_pretty(value).unwrap()).unwrap();
}

async fn project(label: &str) -> PathBuf {
    let dir = fresh_dir(label);
    run(&dir, &["init", ".", "--runtimes", "runtime.wasi"])
        .await
        .unwrap();
    dir
}

fn route(steps: &Value) -> Value {
    json!({
        "name": "Clock",
        "version": "1.0.0",
        "trigger": { "http": { "method": "GET", "path": "/clock" } },
        "steps": steps,
        "result": { "iso": "${now.iso}" }
    })
}

#[tokio::test]
async fn time_now_without_a_timezone_needs_no_unknown_timezone_status() {
    let dir = project("tz").await;
    let wf = "workflows/v1/clock/clock.json";
    write(
        &dir,
        wf,
        &route(&json!([{ "name": "now", "node": "time/now@1", "inputs": {} }])),
    );
    let out = run(&dir, &["check"]).await.unwrap();
    assert!(out.starts_with("Check OK"), "{out}");

    let zoned = json!([{ "name": "now", "node": "time/now@1",
        "inputs": { "timezone": "${request.query.tz}" } }]);
    write(&dir, wf, &route(&zoned));
    let err = run(&dir, &["check"]).await.unwrap_err();
    assert!(
        err.message.contains("can fail with \"unknown_timezone\""),
        "{}",
        err.message
    );
}

#[tokio::test]
async fn a_step_reads_a_skipped_step_under_the_same_if() {
    let dir = project("skip").await;
    let steps = |guard: Option<&str>| {
        let mut later = json!({ "name": "later", "node": "data/map@1",
            "inputs": { "at": "${now.iso}" } });
        if let Some(guard) = guard {
            later["if"] = json!(guard);
        }
        json!([
            { "name": "now", "node": "time/now@1", "if": "${request.query.clock} == 'on'", "inputs": {} },
            later
        ])
    };
    let wf = |guard: Option<&str>| {
        let mut wf = route(&steps(guard));
        wf["result"] = json!({ "at": "${later.at}" });
        wf
    };
    let path = "workflows/v1/clock/clock.json";
    write(&dir, path, &wf(Some("${request.query.clock} == 'on'")));
    let out = run(&dir, &["check"]).await.unwrap();
    assert!(out.starts_with("Check OK"), "{out}");
    write(&dir, path, &wf(None));
    let err = run(&dir, &["check"]).await.unwrap_err();
    assert!(
        err.message
            .contains("reads step \"now\", which may not have run"),
        "{}",
        err.message
    );
}

#[tokio::test]
async fn check_names_schema_keywords_the_host_does_not_check() {
    let dir = project("keywords").await;
    let contract = json!({
        "id": "shop/tag@1",
        "input": { "type": "object", "properties": {
            "kind": { "oneOf": [{ "const": "a" }, { "const": "b" }] },
            "code": { "type": "string", "not": { "const": "x" } }
        } },
        "output": { "type": "object", "additionalProperties": false, "properties": {} },
        "errors": [], "effects": []
    });
    write(&dir, "nodes/v1/shop/tag/tag.contract.json", &contract);
    let out = run(&dir, &["check"]).await.unwrap();
    assert!(out.contains("Schemas: 1 warning(s)"), "{out}");
    assert!(
        out.contains("tag.contract.json: input properties.code: \"not\" is not checked"),
        "{out}"
    );

    let mut wrong = contract.clone();
    wrong["input"]["properties"]["code"] = json!({ "type": "string" });
    wrong["errors"] = json!(["bad_code"]);
    wrong["errorInputs"] = json!({ "bad_code": ["kode"] });
    write(&dir, "nodes/v1/shop/tag/tag.contract.json", &wrong);
    let err = run(&dir, &["check"]).await.unwrap_err();
    assert!(
        err.message
            .contains("errorInputs \"bad_code\" names input \"kode\""),
        "{}",
        err.message
    );
}

/// ADR 0046 (BLOK-211/212): `check` describes `queries/*.sql` on the migrated database, so a
/// `db/query@1` step's rows carry their columns: a typo is a check error, a never-null column
/// fills a typed input, and `.blok/queries.d.ts` gives each query's row to TypeScript.
#[tokio::test]
async fn query_rows_are_typed_from_the_migrated_database() {
    let dir = project("query-types").await;
    std::fs::create_dir_all(dir.join("migrations")).unwrap();
    std::fs::write(
        dir.join("migrations/0001_orders.sql"),
        "CREATE TABLE orders (id TEXT PRIMARY KEY NOT NULL, total INTEGER NOT NULL, note TEXT);",
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("queries/orders")).unwrap();
    std::fs::write(
        dir.join("queries/orders/get.sql"),
        "SELECT id, total, note FROM orders WHERE id = :id",
    )
    .unwrap();
    let wf = "workflows/v1/order/order.json";
    let order = |field: &str| {
        json!({
            "name": "Order",
            "version": "1.0.0",
            "trigger": { "http": { "method": "GET", "path": "/orders/:id" } },
            "steps": [{ "name": "order", "node": "db/query@1",
                "inputs": { "query": "orders/get", "params": { "id": "${request.params.id}" } } }],
            "result": { "total": format!("${{order.rows.0.{field}}}") }
        })
    };
    write(&dir, wf, &order("total"));
    run(&dir, &["check"]).await.unwrap();
    let ts = std::fs::read_to_string(dir.join(".blok/queries.d.ts")).unwrap();
    assert!(ts.contains("\"orders/get\""), "{ts}");
    assert!(ts.contains("\"total\": number;"), "{ts}");
    assert!(ts.contains("\"note\": string | null;"), "{ts}");

    write(&dir, wf, &order("totl"));
    let err = run(&dir, &["check"]).await.unwrap_err();
    assert!(err.message.contains("totl"), "{}", err.message);
}
