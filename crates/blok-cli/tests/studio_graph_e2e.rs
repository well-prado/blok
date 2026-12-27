//! Studio opens a workflow's file at the block a person clicked (ADR 0073): every step of the
//! example apps, and of a project with a workflow in each language, points at the lines that write it.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use blok_cli::project::load_project_units;
use blok_domain::HostOs;
use blok_engine::{FakeBinaryProbe, HostBinaryProbe};
use serde_json::{Value, json};
use tower::ServiceExt;

/// Every entry that names a node, with its JSON pointer.
fn steps(value: &Value, at: &str, out: &mut Vec<(String, String)>) {
    match value {
        Value::Object(map) => {
            if let Some(node) = map.get("node").and_then(Value::as_str) {
                out.push((at.to_owned(), node.to_owned()));
            }
            for (key, inner) in map.iter().filter(|(key, _)| *key != "inputs") {
                steps(inner, &format!("{at}/{key}"), out);
            }
        }
        Value::Array(items) => {
            for (index, inner) in items.iter().enumerate() {
                steps(inner, &format!("{at}/{index}"), out);
            }
        }
        _ => {}
    }
}

#[test]
fn every_step_of_the_examples_is_on_the_lines_it_says() {
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let mut seen = 0;
    for app in ["taskhub", "saas-pilot", "polyglot-chain", "every-form"] {
        let dir = examples.join(app);
        let loaded = load_project_units(&dir).unwrap();
        for (id, _) in &loaded.workflows {
            let source = &loaded.workflow_reader.sources()[id];
            let text = std::fs::read_to_string(dir.join(&source.file)).unwrap();
            let doc: Value = serde_json::from_str(&text).unwrap();
            let mut found = Vec::new();
            steps(&doc["steps"], "/steps", &mut found);
            for (at, node) in found {
                let (first, last) = source.lines[&at];
                let lines = text.lines().skip(first as usize - 1);
                let lines: Vec<&str> = lines.take((last - first + 1) as usize).collect();
                let code = lines.join("\n");
                let code = code.trim().trim_end_matches(',');
                // On lines of its own, the text there is the whole step and nothing more.
                if let Ok(written) = serde_json::from_str::<Value>(code) {
                    assert_eq!(Some(&written), doc.pointer(&at), "{} {at}", source.file);
                }
                assert!(code.contains(&node), "{} {at}: {code}", source.file);
                seen += 1;
            }
        }
    }
    assert!(seen > 70, "{seen}");
}

fn write(dir: &Path, rel: &str, text: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

const TS: &str = r#"export default workflow({ trigger: queue("orders") }, async ({ request, step }) => {
  if (request.body.big == true) {
    await step(data.map, { big: true });
  }
  return { done: true };
});
"#;

const RS: &str = r#"use blok::prelude::*;

#[workflow(queue = "refunds")]
async fn refund(request: Request<Refund>) -> Flow<()> {
    let back = step(
        data::map,
        Data { id: request.body.id },
    )
    .await?;
    Ok(())
}
"#;

const JSON: &str = r#"{
  "name": "orders/list",
  "trigger": { "http": { "method": "GET", "path": "/orders",
    "auth": { "mode": "required", "access": "own" } } },
  "steps": [
    { "name": "found", "node": "data/map@1", "inputs": { "rows": 1 } }
  ],
  "result": { "rows": "${found.rows}" }
}"#;

const CONFIG: &str = r#"{
  "name": "shop", "version": "1.0.0",
  "access": { "own": { "node": "data/map@1", "inputs": { "admin": true }, "allow": "${access.admin} == true" } }
}"#;

async fn get(app: &Router, path: &str) -> Value {
    let request = Request::get(format!("/__blok/api/v1{path}"));
    let answer = app.clone().oneshot(request.body(Body::empty()).unwrap());
    let body = axum::body::to_bytes(answer.await.unwrap().into_body(), usize::MAX).await;
    serde_json::from_slice(&body.unwrap()).unwrap()
}

fn fresh_dir() -> PathBuf {
    let name = format!("blok-studio-graph-{}", std::process::id());
    let dir = std::env::temp_dir().join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn a_block_points_at_its_code_in_every_language() {
    let dir = fresh_dir();
    write(&dir, "blok.json", CONFIG);
    write(&dir, "workflows/v1/orders/list/list.json", JSON);
    write(&dir, "workflows/v1/big/big.ts", TS);
    write(&dir, "workflows/v1/refund/refund.rs", RS);
    let probe = Arc::new(FakeBinaryProbe::new(HostOs::Linux).with_binary("node", "22.12.0"));
    let probe = probe as Arc<dyn HostBinaryProbe>;
    let app = blok_cli::commands::dev::build_project_dev_server(&dir, None, probe)
        .await
        .unwrap()
        .into_router();

    let listed = get(&app, "/workflows").await;
    let listed = listed["workflows"].as_array().unwrap();
    assert_eq!(listed.len(), 3, "{listed:?}");

    let graph = get(&app, "/workflows/workflows/orders/list@1").await;
    let entries = graph["entries"].as_array().unwrap();
    // The rule's step and its refusal come first and are written nowhere in the file.
    assert_eq!(entries.len(), 3, "{graph}");
    assert!(entries[..2].iter().all(|e| e["fromAccessRule"] == true));
    assert_eq!(entries[2]["lines"], json!({ "first": 6, "last": 6 }));

    let graph = get(&app, "/workflows/workflows/big@1").await;
    let about = &graph["workflow"];
    assert_eq!(about["file"], "workflows/v1/big/big.ts");
    assert_eq!(
        (&about["language"], &about["editable"]),
        (&json!("typescript"), &json!(false))
    );
    let block = &graph["entries"][0];
    assert_eq!(block["lines"], json!({ "first": 2, "last": 4 }));
    let inner = &block["branches"][0]["entries"][0];
    assert_eq!(inner["lines"], json!({ "first": 3, "last": 3 }), "{graph}");

    let graph = get(&app, "/workflows/workflows/refund@1").await;
    assert_eq!(graph["workflow"]["language"], "rust");
    assert_eq!(
        graph["entries"][0]["lines"],
        json!({ "first": 5, "last": 9 }),
        "{graph}"
    );
    let _ = std::fs::remove_dir_all(dir);
}
