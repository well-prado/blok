//! A TypeScript or Rust workflow names a project workflow as a step (ADR 0035, BLOK-96):
//! `workflows.charge` / `workflows::charge` lower to `workflows/charge@1`, `blokctl check` types
//! the step against the child's body and result, and the route runs the child inside its run.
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
    let dir = std::env::temp_dir().join(format!("blok-wf-step-{label}-{nanos}"));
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

fn write(dir: &Path, rel: &str, text: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

const CHARGE: &str = r#"{
  "name": "Charge",
  "trigger": { "http": { "method": "POST", "path": "/charge",
    "body": { "type": "object", "required": ["cents"], "additionalProperties": false,
              "properties": { "cents": { "type": "integer" } } } } },
  "steps": [{ "name": "calc", "node": "data/map@1", "inputs": { "charged": "${request.body.cents}" } }],
  "result": { "charged": "${calc.charged}" }
}"#;

const CHECKOUT_TS: &str = r#"
export default workflow({ trigger: http.post("/checkout") }, async ({ request, step }) => {
  const first = await step(workflows.charge, { cents: request.body.a });
  const second = await step(workflows.charge, { cents: request.body.b });
  return { first: first.charged, second: second.charged };
});
"#;

const REFUND_RS: &str = r#"
use blok::prelude::*;

#[workflow(http = "POST /refund")]
async fn refund(request: Request<Refund>) -> Flow<Charged> {
    let back = step(workflows::charge, Charge { cents: request.body.cents }).await?;
    Ok(back)
}
"#;

const AGAIN_TS: &str = r#"
export default workflow({ trigger: http.post("/again") }, async ({ request, step }) => {
  const done = await step(workflows.checkout, { a: request.body.a, b: request.body.a });
  return { total: done.first };
});
"#;

const CHECKOUT_TEST: &str = r#"{
  "cases": [{
    "name": "runs the child twice",
    "request": { "body": { "a": 3, "b": 4 } },
    "expect": { "status": 200, "body": { "first": 3, "second": 4 } }
  }]
}"#;

#[tokio::test]
async fn typescript_and_rust_workflows_call_a_workflow_as_a_step() {
    let root = fresh_dir("app");
    cli(&root, &["init", "app", "--runtimes", "runtime.nodejs"])
        .await
        .unwrap();
    let app = root.join("app");
    let _ = std::fs::remove_dir_all(app.join("workflows"));
    write(&app, "workflows/v1/charge/charge.json", CHARGE);
    write(&app, "workflows/v1/checkout/checkout.ts", CHECKOUT_TS);
    write(
        &app,
        "workflows/v1/checkout/checkout.test.json",
        CHECKOUT_TEST,
    );
    write(&app, "workflows/v1/refund/refund.rs", REFUND_RS);

    // `again.ts` sorts before `checkout.ts` and names it: it loads in a later round.
    write(&app, "workflows/v1/again/again.ts", AGAIN_TS);
    let out = cli(&app, &["check"]).await.unwrap();
    assert!(out.contains("4 workflow(s) validated"), "{out}");
    let dts = std::fs::read_to_string(app.join(".blok/workflow.d.ts")).unwrap();
    assert!(
        dts.contains("export declare const workflows: {") && dts.contains("charge: Node<"),
        "{dts}"
    );
    let out = cli(&app, &["test", "workflows/checkout"]).await.unwrap();
    assert!(out.contains("1 passed, 0 failed"), "{out}");

    // A step's input is checked against the child's body.
    write(
        &app,
        "workflows/v1/checkout/checkout.ts",
        &CHECKOUT_TS.replace("{ cents: request.body.a }", "{ amount: request.body.a }"),
    );
    let err = cli(&app, &["check"]).await.unwrap_err();
    assert_eq!(err.code, "workflow_check_failed");
    assert!(
        err.message.contains("workflows/checkout@1"),
        "{}",
        err.message
    );

    // An unknown workflow path is still refused, by its file and place.
    write(
        &app,
        "workflows/v1/checkout/checkout.ts",
        &CHECKOUT_TS.replace(
            "workflows.charge, { cents: request.body.a }",
            "workflows.chrage, { cents: request.body.a }",
        ),
    );
    let err = cli(&app, &["check"]).await.unwrap_err();
    assert!(err.message.contains("workflows.chrage"), "{}", err.message);
}
