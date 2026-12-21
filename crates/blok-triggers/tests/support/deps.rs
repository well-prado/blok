//! Shared steps of the `polyglot_deps_<lang>` tests (ADR 0042): a project with one node whose
//! contract declares a package, its worker prepared (locked, installed) and called.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use blok_domain::{JsonSchema, NodeContract};
use blok_engine::EngineBuilder;
use blok_triggers::{
    LocalScriptNodeHandler, LocalWorkerPool, POLYGLOT_REQUIRE_ENV, PolyHandler, PolyLang,
    polyglot_required, prepare_poly_workers,
};
use serde_json::{Value, json};

pub const NODE_ID: &str = "demo/pkg@1";

/// Whether to run: `BLOK_POLYGLOT_E2E=1` (the test downloads packages) and every tool present.
/// A skip fails when `BLOK_POLYGLOT_REQUIRE` names the language.
pub fn ready(lang: PolyLang, tools: &[&str]) -> bool {
    let why = if std::env::var("BLOK_POLYGLOT_E2E").as_deref() != Ok("1") {
        "package tests are off (set BLOK_POLYGLOT_E2E=1)".to_owned()
    } else if let Some(missing) = tools.iter().find(|tool| {
        let key = format!("BLOK_{}_BIN", tool.to_ascii_uppercase());
        let bin = std::env::var(key).unwrap_or_else(|_| (**tool).to_owned());
        !std::process::Command::new(bin)
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success())
    }) {
        format!("`{missing}` is not installed")
    } else {
        return true;
    };
    assert!(
        !polyglot_required(lang.slug()),
        "{} is required by {POLYGLOT_REQUIRE_ENV} but {why}",
        lang.slug()
    );
    eprintln!("skip {}: {why}", lang.slug());
    false
}

/// A fresh project with node `pkg` in `lang`: `source` as its handler, `packages` as its
/// contract's `uses.packages`.
pub fn project(
    lang: PolyLang,
    file: &str,
    source: &str,
    packages: &Value,
) -> (PathBuf, PolyHandler) {
    let dir =
        std::env::temp_dir().join(format!("blok-deps-{}-{}", lang.slug(), std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let node_dir = dir.join("nodes/v1/pkg");
    std::fs::create_dir_all(&node_dir).unwrap();
    set_packages(&node_dir, packages);
    std::fs::write(node_dir.join(file), source).unwrap();
    let handler = PolyHandler {
        lang,
        node_id: NODE_ID.to_owned(),
        path: node_dir.join(file),
        types: None,
    };
    (dir, handler)
}

pub fn set_packages(node_dir: &Path, packages: &Value) {
    let contract = json!({ "id": NODE_ID, "uses": { "packages": packages } });
    std::fs::write(node_dir.join("pkg.contract.json"), contract.to_string()).unwrap();
}

/// Prepares the worker (resolving and installing the packages), calls the node with `input` and
/// returns its output and how long the preparation took.
pub async fn call(dir: &Path, handler: &PolyHandler, input: Value) -> (Value, std::time::Duration) {
    let started = Instant::now();
    let workers = prepare_poly_workers(dir, std::slice::from_ref(handler)).await;
    let took = started.elapsed();
    let launch = match workers.get(&handler.lang) {
        Some(Ok(launch)) => Arc::clone(launch),
        Some(Err(err)) => panic!("{} worker failed to prepare: {err}", handler.lang.slug()),
        None => panic!("{} worker missing", handler.lang.slug()),
    };
    let mut output = BTreeMap::new();
    output.insert("value".to_owned(), JsonSchema::kind("string"));
    let contract = NodeContract::new(
        NODE_ID,
        JsonSchema::object(BTreeMap::new(), vec![]),
        JsonSchema::object(output, vec!["value".to_owned()]).closed(),
    );
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(LocalScriptNodeHandler::new(
            contract,
            launch,
            handler.path.clone(),
            Arc::new(LocalWorkerPool::new()),
        )))
        .build()
        .unwrap();
    (engine.call(NODE_ID, input).await.unwrap(), took)
}
