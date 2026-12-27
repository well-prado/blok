//! End-to-end tests proving zero process-per-step persistent local workers for Node.js, Bun, and Python 3.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::collections::BTreeMap;
use std::sync::Arc;

use blok_domain::{ConnectionRequirement, JsonSchema, NodeContract};
use blok_engine::{EngineBuilder, MemorySecretStore, SecretStore};
use blok_triggers::{LocalScriptNodeHandler, LocalWorkerKind, LocalWorkerPool};
use serde_json::json;

fn fresh_dir(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-worker-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn persistent_workers_reuse_single_pid_for_nodejs_bun_and_python3() {
    let dir = fresh_dir("polyglot");

    // 1. Node.js ESM handler (prints to console.log, reads S10 connection, returns process.pid)
    let js_path = dir.join("greet.mjs");
    std::fs::write(
        &js_path,
        r#"
export default async function execute(input, ctx) {
  console.log("debug log must not corrupt NDJSON protocol");
  if (input.name === "bad") {
    const err = new Error("forbidden name");
    err.code = "forbidden_name";
    throw err;
  }
  return {
    greeting: `Hello, ${input.name}!`,
    pid: process.pid,
    apiKey: ctx.connections?.demo?.apiKey ?? "none",
  };
}
"#,
    )
    .unwrap();

    // 2. Python 3 handler (prints to stdout, returns os.getpid())
    let py_path = dir.join("double.py");
    std::fs::write(
        &py_path,
        r#"
import os

def execute(input, ctx):
    print("python debug log must go to stderr")
    return {"doubled": input["n"] * 2, "pid": os.getpid()}
"#,
    )
    .unwrap();

    // 3. Bun TypeScript handler
    let ts_path = dir.join("upper.ts");
    std::fs::write(
        &ts_path,
        r"
export default function execute(input: { text: string }): { upper: string; pid: number } {
  return { upper: input.text.toUpperCase(), pid: process.pid };
}
",
    )
    .unwrap();

    let mut js_in = BTreeMap::new();
    js_in.insert("name".to_owned(), JsonSchema::kind("string"));
    let mut js_out = BTreeMap::new();
    js_out.insert("greeting".to_owned(), JsonSchema::kind("string"));
    js_out.insert("pid".to_owned(), JsonSchema::kind("integer"));
    js_out.insert("apiKey".to_owned(), JsonSchema::kind("string"));
    let mut js_contract = NodeContract::new(
        "demo/js-greet@1",
        JsonSchema::object(js_in, vec!["name".to_owned()]),
        JsonSchema::object(
            js_out,
            vec!["greeting".to_owned(), "pid".to_owned(), "apiKey".to_owned()],
        )
        .closed(),
    );
    js_contract.errors.push("forbidden_name".to_owned());
    js_contract.connections.insert(
        "demo".to_owned(),
        ConnectionRequirement {
            provider: "demo".to_owned(),
            optional: false,
        },
    );

    let mut py_in = BTreeMap::new();
    py_in.insert("n".to_owned(), JsonSchema::kind("integer"));
    let mut py_out = BTreeMap::new();
    py_out.insert("doubled".to_owned(), JsonSchema::kind("integer"));
    py_out.insert("pid".to_owned(), JsonSchema::kind("integer"));
    let py_contract = NodeContract::new(
        "demo/py-double@1",
        JsonSchema::object(py_in, vec!["n".to_owned()]),
        JsonSchema::object(py_out, vec!["doubled".to_owned(), "pid".to_owned()]).closed(),
    );

    let mut ts_in = BTreeMap::new();
    ts_in.insert("text".to_owned(), JsonSchema::kind("string"));
    let mut ts_out = BTreeMap::new();
    ts_out.insert("upper".to_owned(), JsonSchema::kind("string"));
    ts_out.insert("pid".to_owned(), JsonSchema::kind("integer"));
    let ts_contract = NodeContract::new(
        "demo/bun-upper@1",
        JsonSchema::object(ts_in, vec!["text".to_owned()]),
        JsonSchema::object(ts_out, vec!["upper".to_owned(), "pid".to_owned()]).closed(),
    );

    let pool = Arc::new(LocalWorkerPool::new());
    let mut secrets = MemorySecretStore::new();
    let mut fields = BTreeMap::new();
    fields.insert("apiKey".to_owned(), "sk_secret_123".to_owned());
    secrets.insert("demo-conn", fields);

    let (engine, _) = EngineBuilder::new()
        .secrets(Arc::new(secrets) as Arc<dyn SecretStore>)
        .node(Arc::new(LocalScriptNodeHandler::new(
            js_contract,
            Arc::new(LocalWorkerKind::NodeJs.launch()),
            js_path,
            Arc::clone(&pool),
        )))
        .node(Arc::new(LocalScriptNodeHandler::new(
            py_contract,
            Arc::new(LocalWorkerKind::Python3.launch()),
            py_path,
            Arc::clone(&pool),
        )))
        .node(Arc::new(LocalScriptNodeHandler::new(
            ts_contract,
            Arc::new(LocalWorkerKind::Bun.launch()),
            ts_path,
            Arc::clone(&pool),
        )))
        .build()
        .unwrap();

    // Node.js: call twice, assert identical persistent PID + S10 connection injection + declared error
    let mut connect = BTreeMap::new();
    connect.insert("demo".to_owned(), "demo-conn".to_owned());
    let js1 = engine
        .call_with_options(
            "demo/js-greet@1",
            json!({ "name": "Wellington" }),
            blok_engine::CallOptions {
                connect: connect.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let js2 = engine
        .call_with_options(
            "demo/js-greet@1",
            json!({ "name": "Blok" }),
            blok_engine::CallOptions {
                connect: connect.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(js1["greeting"], "Hello, Wellington!");
    assert_eq!(js1["apiKey"], "sk_secret_123");
    assert_eq!(
        js1["pid"], js2["pid"],
        "Node worker must reuse a single PID"
    );

    let biz_err = engine
        .call_with_options(
            "demo/js-greet@1",
            json!({ "name": "bad" }),
            blok_engine::CallOptions {
                connect: connect.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(biz_err.code, "forbidden_name");

    // Verify worker survived the controlled business error with the SAME PID!
    let js3 = engine
        .call_with_options(
            "demo/js-greet@1",
            json!({ "name": "StillAlive" }),
            blok_engine::CallOptions {
                connect,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(js1["pid"], js3["pid"]);

    // Python 3: call twice, assert identical persistent PID
    let py1 = engine
        .call("demo/py-double@1", json!({ "n": 21 }))
        .await
        .unwrap();
    let py2 = engine
        .call("demo/py-double@1", json!({ "n": 50 }))
        .await
        .unwrap();
    assert_eq!(py1["doubled"], 42);
    assert_eq!(py2["doubled"], 100);
    assert_eq!(
        py1["pid"], py2["pid"],
        "Python worker must reuse a single PID"
    );

    // Bun TypeScript: call twice, assert identical persistent PID
    let ts1 = engine
        .call("demo/bun-upper@1", json!({ "text": "blok 3" }))
        .await
        .unwrap();
    let ts2 = engine
        .call("demo/bun-upper@1", json!({ "text": "rust" }))
        .await
        .unwrap();
    assert_eq!(ts1["upper"], "BLOK 3");
    assert_eq!(ts2["upper"], "RUST");
    assert_eq!(ts1["pid"], ts2["pid"], "Bun worker must reuse a single PID");

    let _ = std::fs::remove_dir_all(&dir);
}

/// A frame read where it lands: after native output on the same line, at 13 KB and at 1 MiB,
/// and refused (the worker replaced) when it is not UTF-8.
#[tokio::test]
async fn large_frames_and_frames_after_native_output_cross_intact() {
    let dir = fresh_dir("frames");
    let py_path = dir.join("blob.py");
    std::fs::write(
        &py_path,
        r#"
import os

def execute(input, ctx):
    if input["mode"] == "bad-utf8":
        os.write(1, b'\x1e{"ok": true, "output": {"blob": "\xff", "pid": 1}}\n')
    else:
        os.write(1, b"native output, no newline ")
    return {"blob": "é" + "x" * input["n"], "pid": os.getpid()}
"#,
    )
    .unwrap();
    let mut input = BTreeMap::new();
    input.insert("mode".to_owned(), JsonSchema::kind("string"));
    input.insert("n".to_owned(), JsonSchema::kind("integer"));
    let mut output = BTreeMap::new();
    output.insert("blob".to_owned(), JsonSchema::kind("string"));
    output.insert("pid".to_owned(), JsonSchema::kind("integer"));
    let contract = NodeContract::new(
        "demo/blob@1",
        JsonSchema::object(input, vec!["mode".to_owned(), "n".to_owned()]),
        JsonSchema::object(output, vec!["blob".to_owned(), "pid".to_owned()]).closed(),
    );
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(LocalScriptNodeHandler::new(
            contract,
            Arc::new(LocalWorkerKind::Python3.launch()),
            py_path,
            Arc::new(LocalWorkerPool::new()),
        )))
        .build()
        .unwrap();

    let mut pids = Vec::new();
    for n in [13_000, 1 << 20] {
        let out = engine
            .call("demo/blob@1", json!({ "mode": "ok", "n": n }))
            .await
            .unwrap();
        let blob = out["blob"].as_str().unwrap();
        assert_eq!(blob.len(), n + 2, "\u{e9} is two bytes");
        assert!(blob.starts_with('\u{e9}'));
        pids.push(out["pid"].clone());
    }
    assert_eq!(
        pids[0], pids[1],
        "the worker survives a frame after native output"
    );

    let err = engine
        .call("demo/blob@1", json!({ "mode": "bad-utf8", "n": 1 }))
        .await
        .unwrap_err();
    assert!(
        err.message.contains("invalid worker JSON response"),
        "{err:?}"
    );
    let after = engine
        .call("demo/blob@1", json!({ "mode": "ok", "n": 1 }))
        .await
        .unwrap();
    assert_ne!(
        after["pid"], pids[0],
        "a worker that broke the protocol is replaced"
    );
}

/// BLOK-529: a catalog node imports its helpers without an extension, which Bun resolves; the
/// Node.js worker does too, and still names the file that is not there.
#[tokio::test]
async fn nodejs_resolves_a_relative_import_with_no_extension() {
    let dir = fresh_dir("extensions");
    for (file, src) in [
        (
            "ping.ts",
            "import { pong } from \"./lib/client\";\nimport { twice } from \"./lib\";\nexport default async (): Promise<object> => ({ said: twice(pong) });\n",
        ),
        (
            "lib/client.ts",
            "import { word } from \"./words\";\nexport const pong: string = word;\n",
        ),
        ("lib/words.mjs", "export const word = \"pong\";\n"),
        (
            "lib/index.ts",
            "export const twice = (text: string) => text + text;\n",
        ),
        (
            "lost.ts",
            "import { gone } from \"./lib/gone\";\nexport default async () => ({ said: gone });\n",
        ),
    ] {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, src).unwrap();
    }
    let output = JsonSchema::object(
        BTreeMap::from([("said".to_owned(), JsonSchema::kind("string"))]),
        vec!["said".to_owned()],
    )
    .closed();
    let pool = Arc::new(LocalWorkerPool::new());
    let node = |id: &str, file: &str| {
        Arc::new(LocalScriptNodeHandler::new(
            NodeContract::new(
                id,
                JsonSchema::object(BTreeMap::new(), vec![]),
                output.clone(),
            ),
            Arc::new(LocalWorkerKind::NodeJs.launch()),
            dir.join(file),
            Arc::clone(&pool),
        ))
    };
    let (engine, _) = EngineBuilder::new()
        .node(node("demo/ping@1", "ping.ts"))
        .node(node("demo/lost@1", "lost.ts"))
        .build()
        .unwrap();
    let out = engine.call("demo/ping@1", json!({})).await.unwrap();
    assert_eq!(out, json!({ "said": "pongpong" }));
    let err = engine.call("demo/lost@1", json!({})).await.unwrap_err();
    assert!(err.message.contains("lib/gone'"), "{err:?}");
}
