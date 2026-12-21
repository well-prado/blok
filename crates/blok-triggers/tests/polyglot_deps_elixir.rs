//! ADR 0042, Elixir: a handler that declares a Hex package (`jason`) in its contract is refused
//! until `deps::lock` writes `locks/elixir/mix.lock`, then runs on the persistent worker, which
//! loads the package with `Mix.install` from that lock; a second prepare reuses the install, the
//! installed build starts with no network, and a contract edited without relocking is refused.
//!
//! Runs with `BLOK_POLYGLOT_E2E=1` (it downloads from hex.pm) and Elixir installed; a skip prints
//! `skip elixir`, and `BLOK_POLYGLOT_REQUIRE=elixir` (or `all`) turns it into a failure.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "support/deps.rs"]
mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use blok_domain::{JsonSchema, NodeContract};
use blok_engine::{NodeContext, NoopLogger};
use blok_triggers::polyglot::deps;
use blok_triggers::{
    PersistentLocalWorker, PolyHandler, PolyLang, WorkerLaunch, discover_poly_handler,
    polyglot_required, prepare_poly_workers,
};
use serde_json::json;

const NODE_ID: &str = "demo/encode@1";

const HANDLER: &str = r#"defmodule Demo.Encode do
  def execute(input, _ctx) do
    %{"json" => Jason.encode!(%{"name" => input["name"]}), "jason" => to_string(Application.spec(:jason, :vsn))}
  end
end
"#;

const GREET: &str = r#"defmodule Demo.Greet do
  def execute(input, _ctx), do: %{"id" => Jason.encode!(%{"name" => input["name"]})}
end
"#;

const PLAIN: &str = r#"defmodule Demo.Plain do
  def execute(_input, _ctx), do: %{"loaded" => Code.ensure_loaded?(Jason)}
end
"#;

fn ready() -> bool {
    let why = if std::env::var("BLOK_POLYGLOT_E2E").as_deref() != Ok("1") {
        "it downloads from hex.pm (set BLOK_POLYGLOT_E2E=1)"
    } else if !std::process::Command::new(blok_triggers::tool_binary("elixir"))
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
    {
        "its toolchain is not installed (elixir)"
    } else {
        return true;
    };
    assert!(!polyglot_required("elixir"), "elixir is required but {why}");
    eprintln!("skip elixir: {why}");
    false
}

fn project(label: &str, contract: &str, source: &str) -> (std::path::PathBuf, PolyHandler) {
    let dir = std::env::temp_dir().join(format!("blok-deps-elixir-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let node_dir = dir.join("nodes/v1/encode");
    std::fs::create_dir_all(&node_dir).unwrap();
    std::fs::write(node_dir.join("encode.contract.json"), contract).unwrap();
    std::fs::write(node_dir.join("encode.ex"), source).unwrap();
    let (lang, path) = discover_poly_handler(&node_dir.join("encode.contract.json")).unwrap();
    assert_eq!(lang, PolyLang::Elixir);
    let handler = PolyHandler {
        lang,
        node_id: NODE_ID.to_owned(),
        path,
        types: None,
    };
    (dir, handler)
}

async fn launch(dir: &Path, handler: &PolyHandler) -> Arc<WorkerLaunch> {
    let workers = prepare_poly_workers(dir, std::slice::from_ref(handler)).await;
    match workers.get(&PolyLang::Elixir) {
        Some(Ok(launch)) => Arc::clone(launch),
        other => panic!("elixir worker failed to prepare: {other:?}"),
    }
}

async fn call(launch: Arc<WorkerLaunch>, handler: &PolyHandler) -> serde_json::Value {
    let mut output = std::collections::BTreeMap::new();
    output.insert("json".to_owned(), JsonSchema::kind("string"));
    let contract = NodeContract::new(
        NODE_ID,
        JsonSchema::object(std::collections::BTreeMap::new(), vec![]),
        JsonSchema::object(output, vec![]),
    );
    let ctx = NodeContext::new(contract, Arc::new(NoopLogger));
    let pool = PersistentLocalWorker::new(launch);
    pool.execute(NODE_ID, &handler.path, &json!({ "name": "Ada" }), &ctx)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_elixir_handler_uses_a_locked_hex_package() {
    support::prove(support::Case {
        lang: PolyLang::Elixir,
        file: "greet.ex",
        source: GREET,
        probe: ("elixir", "--version"),
        package: ("jason", "~> 1.4", "~> 1.3"),
        lock_files: &["mix.lock"],
        input: "blok.dev",
        expected: r#"{"name":"blok.dev"}"#,
    })
    .await;
}

/// `blokctl deps lock`, as the CLI runs it.
async fn lock(dir: &Path, handler: &PolyHandler) {
    let handlers = std::slice::from_ref(handler);
    let uses = deps::uses_of(handlers).unwrap();
    let wanted = deps::wanted(handlers, &uses)
        .unwrap()
        .remove(&PolyLang::Elixir)
        .unwrap();
    deps::lock(dir, PolyLang::Elixir, &[handler], &wanted)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_installed_elixir_build_is_reused_and_starts_offline() {
    if !ready() {
        return;
    }
    let contract = r#"{ "uses": { "packages": { "jason": "~> 1.4" } } }"#;
    let (dir, handler) = project("jason", contract, HANDLER);
    lock(&dir, &handler).await;
    let first = launch(&dir, &handler).await;
    assert!(
        first.args.iter().any(|a| a == "--blok-deps"),
        "{:?}",
        first.args
    );
    let lock = std::fs::read_to_string(dir.join("locks/elixir/mix.lock")).unwrap();
    assert!(lock.contains("\"jason\": {:hex, :jason"), "{lock}");

    let out = call(Arc::clone(&first), &handler).await;
    assert_eq!(out["json"], r#"{"name":"Ada"}"#);
    assert!(out["jason"].as_str().unwrap().starts_with("1."), "{out}");

    let started = Instant::now();
    let again = launch(&dir, &handler).await;
    assert_eq!(again.args, first.args);
    assert!(
        started.elapsed().as_secs() < 5,
        "an unchanged install must be reused"
    );

    // The installed packages load with no network (as in the image, where `serve` runs offline).
    let shipped = std::fs::read_to_string(dir.join(".blok/build/elixir/mix.lock")).unwrap();
    assert_eq!(shipped, lock);
    let mut offline = (*first).clone();
    offline.program = "env".to_owned();
    let mut args = vec![
        "HTTPS_PROXY=http://127.0.0.1:9".to_owned(),
        "https_proxy=http://127.0.0.1:9".to_owned(),
        "HEX_OFFLINE=1".to_owned(),
        blok_triggers::tool_binary("elixir"),
    ];
    args.extend(first.args.iter().cloned());
    offline.args = args;
    let out = call(Arc::new(offline), &handler).await;
    assert_eq!(out["json"], r#"{"name":"Ada"}"#);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_elixir_worker_with_no_packages_starts_as_before() {
    if !ready() {
        return;
    }
    let (dir, handler) = project("plain", "{}", PLAIN);
    let launch = launch(&dir, &handler).await;
    let path = handler.path.to_str().unwrap();
    assert_eq!(launch.args.len(), 5, "{:?}", launch.args);
    assert_eq!(launch.args[0], "--erl");
    assert_eq!(launch.args[2], "-e");
    assert_eq!(launch.args[4], path);
    assert!(!dir.join(".blok/build/elixir").exists());
    assert!(!dir.join("locks").exists());
    let out = call(launch, &handler).await;
    assert_eq!(out["loaded"], false);
    let _ = std::fs::remove_dir_all(&dir);
}
